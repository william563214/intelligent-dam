use crate::metadata_merge::{origin_from_scrape_source, ScrapeMergeInput};
use crate::settings::{sanitize_error_message, settings_secrets, AppSettings};
use crate::theporndb::{
    self, reqwest_json_get_probe, JsonGetProbe, ScrapeCandidate, ThePornDbOutcome,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::fs;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use regex::Regex;
use walkdir::WalkDir;

/// Result of trying enabled scrape sources in priority order.
#[derive(Debug, Clone)]
pub enum ScrapeRunResult {
    Matched {
        metadata: ScrapedMetadata,
        source_type: String,
    },
    /// Several hits, or a doubtful one — UI must pick before merge write (#103).
    NeedsChoice {
        /// Scrape source key: stashdb | theporndb
        source: String,
        candidates: Vec<ScrapeCandidate>,
    },
}

/// Told once for the whole library, since it is not about one video
#[allow(non_upper_case_globals)]
pub(crate) const no_source_set_up: &str =
    "沒有可用的刮削來源，請到「設定」開啟至少一個來源，並填入它的路徑或金鑰";

/// No source had a match
#[derive(Debug)]
pub struct ScrapeFailed {
    message: String,
    /// Every source was unreachable, too busy, not set up or could not be asked. Nothing is known about the
    /// video itself, so asking again later makes sense
    pub no_answer: bool,
}

#[cfg(test)]
impl ScrapeFailed {
    pub fn for_test(no_answer: bool) -> Self {
        Self {
            message: "test".to_string(),
            no_answer,
        }
    }
}

impl std::fmt::Display for ScrapeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ScrapeFailed {}

fn extract_xml_tag(content: &str, tag: &str) -> Option<String> {
    let pattern = format!(r"<{}>(.*?)</{}>", tag, tag);
    if let Ok(re) = Regex::new(&pattern) {
        if let Some(cap) = re.captures(content) {
            if let Some(text) = cap.get(1) {
                return Some(text.as_str().to_string());
            }
        }
    }
    None
}


#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScrapedMetadata {
    pub title: Option<String>,
    pub studio: Option<String>,
    pub release_date: Option<String>,
    pub summary: Option<String>,
    pub cover_image: Option<String>,
    pub tags: Vec<String>,
    pub actors: Vec<String>,
    /// External scene id from the successful source (StashDB scene id etc).
    #[serde(default)]
    pub remote_id: Option<String>,
    /// Source key: avdc | stashdb | theporndb
    #[serde(default)]
    pub source_key: Option<String>,
}

/// Shared scrape → merge input builder used by pipeline and commands
pub fn to_scrape_merge_input(scraped: &ScrapedMetadata, source_type: String) -> ScrapeMergeInput {
    let proposed_source = origin_from_scrape_source(scraped.source_key.as_deref(), &source_type);
    ScrapeMergeInput {
        title: scraped.title.clone(),
        studio: scraped.studio.clone(),
        release_date: scraped.release_date.clone(),
        summary: scraped.summary.clone(),
        cover_image: scraped.cover_image.clone(),
        tags: scraped.tags.clone(),
        actors: scraped.actors.clone(),
        proposed_source,
        source_type,
        existing_sprite: None,
    }
}

/// Soft scrape failure that should degrade to the next source (429 / 5xx / transport).
#[derive(Debug, Clone)]
pub struct SourceFailure {
    pub source: String,
    pub message: String,
    pub retryable_degrade: bool,
    /// The settings or the video lack what this source needs
    pub not_asked: bool,
    pub http_status: Option<u16>,
}

impl SourceFailure {
    pub(crate) fn new(source: &str, message: impl Into<String>, retryable_degrade: bool) -> Self {
        Self {
            source: source.to_string(),
            message: message.into(),
            retryable_degrade,
            not_asked: false,
            http_status: None,
        }
    }

    pub(crate) fn not_asked(mut self) -> Self {
        self.not_asked = true;
        self
    }

    /// False when the source itself said it has nothing for this video. StashDB says so in
    /// a normal answer, ThePornDB with a 404; any other status is about the address or key
    fn had_no_answer(&self) -> bool {
        let refused = |code| code != 404 || self.source != "theporndb";
        self.retryable_degrade || self.not_asked || self.http_status.is_some_and(refused)
    }

    pub(crate) fn with_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub(crate) fn log_line(&self) -> String {
        match self.http_status {
            Some(code) => format!(
                "{} failed (http={}, degrade={}): {}",
                self.source, code, self.retryable_degrade, self.message
            ),
            None => format!(
                "{} failed (degrade={}): {}",
                self.source, self.retryable_degrade, self.message
            ),
        }
    }
}

struct Turns {
    next: Instant,
    /// The source refused us
    closed_until: Instant,
}

/// When each source may be asked next, by address. One for the whole process, because
/// every queue job has its own Tokio runtime
#[allow(non_upper_case_globals)]
static source_turns: Mutex<BTreeMap<String, Turns>> = Mutex::new(BTreeMap::new());

/// So a source that asks for hours does not leave the user looking at a busy scrape
#[allow(non_upper_case_globals)]
const max_hold_back: Duration = Duration::from_secs(60);

#[allow(non_upper_case_globals)]
const default_hold_back_secs: u64 = 2;

fn with_turns<T>(address: &str, now: Instant, change: impl FnOnce(&mut Turns) -> T) -> T {
    let mut all = source_turns.lock().unwrap_or_else(PoisonError::into_inner);
    change(all.entry(address.to_string()).or_insert(Turns { next: now, closed_until: now }))
}

/// Keep `interval_ms` between requests to one source, across all running jobs. Fails like
/// an HTTP 429 when the source refused somebody else meanwhile: queueing again behind
/// them could last until every other job is done
pub(crate) async fn wait_for_turn(
    source: &str,
    address: &str,
    interval_ms: u64,
) -> Result<(), SourceFailure> {
    let now = Instant::now();
    let turn = with_turns(address, now, |turns| {
        let turn = turns.next.max(now);
        turns.next = turn + Duration::from_millis(interval_ms);
        turn
    });
    if turn > now {
        tokio::time::sleep(turn - now).await;
    }
    if with_turns(address, now, |turns| turns.closed_until <= turn) {
        return Ok(());
    }
    Err(still_refusing(source))
}

fn still_refusing(source: &str) -> SourceFailure {
    SourceFailure::new(source, "asked us to slow down (HTTP 429)", true).with_status(429)
}

/// Closed for so long that another source should be asked instead
fn is_closed(address: &str) -> bool {
    let now = Instant::now();
    let soon = now + Duration::from_secs(default_hold_back_secs);
    with_turns(address, now, |turns| turns.closed_until > soon)
}

/// After HTTP 429: nobody asks this source again before its `Retry-After`
pub(crate) fn hold_back(address: &str, retry_after_secs: Option<u64>) {
    let wait = Duration::from_secs(retry_after_secs.unwrap_or(default_hold_back_secs));
    let now = Instant::now();
    let until = now + wait.min(max_hold_back);
    with_turns(address, now, |turns| {
        turns.next = turns.next.max(until);
        turns.closed_until = turns.closed_until.max(until);
    });
}

/// JSON POST probe for GraphQL / REST scrapers (mockable in tests).
pub type JsonPostProbe = Box<
    dyn Fn(
            String,
            Vec<(String, String)>,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<(u16, String), String>> + Send>>
        + Send
        + Sync,
>;

/// The API key is a plain header, which reqwest would also hand to another host
fn same_host_only() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let (to, before) = (attempt.url(), attempt.previous());
        let same = before.last().is_some_and(|from| {
            from.host_str() == to.host_str() && (to.scheme() == "https" || from.scheme() == "http")
        });
        if same && before.len() < 10 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

pub fn reqwest_json_post_probe(timeout: Duration) -> Result<JsonPostProbe, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(same_host_only())
        .build()
        .map_err(|e| format!("無法建立 HTTP 客戶端: {}", e))?;
    Ok(Box::new(move |url, headers, body| {
        let client = client.clone();
        Box::pin(async move {
            let mut req = client.post(&url).header("Content-Type", "application/json");
            for (name, value) in &headers {
                req = req.header(name, value);
            }
            let resp = req.body(body).send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            if status == 429 {
                let wait = theporndb::parse_retry_after_header(resp.headers().get("retry-after"));
                hold_back(&url, wait);
            }
            Ok((status, theporndb::read_answer(resp).await?))
        })
    }))
}

/// GraphQL query for phash match (stash-box public schema; not copied from Stash AGPL code).
/// Prefer `release_date` fall back to deprecated `date`.
#[allow(non_upper_case_globals)]
const stashdb_phash_query: &str = r#"
query FindScenesByPhash($fingerprints: [[FingerprintQueryInput!]!]!) {
  findScenesBySceneFingerprints(fingerprints: $fingerprints) {
    id
    title
    details
    release_date
    date
    studio { name }
    tags { name }
    performers { performer { name } }
    images { url }
  }
}
"#;

#[allow(non_upper_case_globals)]
const stashdb_scene_by_id_query: &str = r#"
query FindSceneById($id: ID!) {
  findScene(id: $id) {
    id
    title
    details
    date
    studio { name }
    tags { name }
    performers { performer { name } }
    images { url }
  }
}
"#;

pub(crate) fn python_bin() -> &'static str {
    // Unix CI images often only ship `python3`; Windows usually has `python`
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

/// AVDC working directory under app data (`{app_data}/avdc/`) like covers/sprites
pub fn avdc_work_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("avdc")
}

fn resolve_avdc_work_dir(file_path: &Path, work_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = work_dir {
        return dir.to_path_buf();
    }
    // Legacy fallback when callers omit work_dir (tests may still pass None)
    // Production scrape paths must pass an explicit directory (#141 N-b)
    std::env::current_dir().unwrap_or_else(|_| {
        file_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(std::env::temp_dir)
    })
}

/// Generous for one video; past this it is stuck and would block the queue
#[allow(non_upper_case_globals)]
const avdc_timeout: Duration = Duration::from_secs(600);

// AV_Data_Capture 整合
/// `work_dir` is where each run gets its own folder; a `config.ini` in it is used.
/// Pass an absolute directory (prefer `avdc_work_dir(app_data)`); None falls back to cwd.
pub async fn scrape_with_avdc(
    file_path: &Path,
    avdc_path: Option<&str>,
    work_dir: Option<&Path>,
) -> Result<ScrapedMetadata> {
    // 確定 AV_Data_Capture 路徑 尚未設定時不猜測 由呼叫端從 Settings 提供
    let avdc_script = avdc_path
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("AV_Data_Capture path not configured"))?;

    let work_dir = resolve_avdc_work_dir(file_path, work_dir);
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let run_dir = work_dir.join(format!("run-{run_id}"));
    fs::create_dir_all(&run_dir).with_context(|| format!("create {}", run_dir.display()))?;
    let result = run_avdc(&avdc_script, file_path, &run_dir, avdc_timeout).and_then(|()| {
        let mut metadata = parse_nfo_file(&find_nfo_file(&run_dir, file_path)?)?;
        // The run folder goes away; the covers folder is the one the page may read
        if let Some(picture) = metadata.cover_image.as_deref().filter(|c| !is_web_url(c)) {
            let covers = crate::scanner::cover_output_dir(work_dir.parent().unwrap_or(&work_dir));
            let kept = covers.join(format!("cover_avdc_{run_id}.jpg"));
            let moved = fs::create_dir_all(&covers).and_then(|()| fs::rename(picture, &kept));
            metadata.cover_image = moved.ok().map(|()| kept.to_string_lossy().into_owned());
        }
        Ok(metadata)
    });
    let _ = fs::remove_dir_all(&run_dir);
    result
}

fn is_web_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

/// 執行 AV_Data_Capture inside `run_dir`, so its relative output lands there.
/// It moves the video it is given into that output, or into `failed`, but only looks at
/// its name. So it gets an empty file of the same name and never the video itself.
fn run_avdc(script: &Path, file_path: &Path, run_dir: &Path, timeout: Duration) -> Result<()> {
    let name = file_path.file_name().context("video has no file name")?;
    let stand_in = run_dir.join(name);
    fs::write(&stand_in, "").with_context(|| format!("create {}", stand_in.display()))?;
    // It looks for config.ini in the folder it runs in
    if let Some(config) = run_dir.parent().map(|d| d.join("config.ini")).filter(|c| c.is_file()) {
        fs::copy(&config, run_dir.join("config.ini"))
            .with_context(|| format!("copy {}", config.display()))?;
    }
    // Even with -a it waits for Enter after a single video
    let enter = run_dir.join("enter");
    fs::write(&enter, "\n\n\n")?;

    let mut cmd = Command::new(python_bin());
    cmd.arg(script)
        .arg(&stand_in)
        .arg("-a") // 自動退出
        .stdin(fs::File::open(&enter)?)
        .current_dir(run_dir);
    let output = crate::ffmpeg::run_with_timeout(cmd, timeout)
        .with_context(|| "Failed to execute AV_Data_Capture")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("AV_Data_Capture failed: {}", stderr);
    }
    Ok(())
}

/// The NFO of a run; its folder holds this one video only
fn find_nfo_file(run_dir: &Path, file_path: &Path) -> Result<PathBuf> {
    WalkDir::new(run_dir)
        .into_iter()
        .flatten()
        .map(walkdir::DirEntry::into_path)
        .find(|p| p.extension().is_some_and(|e| e == "nfo"))
        .with_context(|| format!("NFO file not found for {}", file_path.display()))
}

fn parse_nfo_content(content: &str) -> ScrapedMetadata {
    let title = extract_xml_tag(content, "title");
    // AVDC writes the studio with a "+" at the end, and the plain name as maker
    let studio = extract_xml_tag(content, "maker")
        .filter(|maker| !maker.trim().is_empty())
        .or_else(|| extract_xml_tag(content, "studio"));
    let release_date = extract_xml_tag(content, "releasedate")
        .or_else(|| extract_xml_tag(content, "premiered"));
    let summary = extract_xml_tag(content, "plot");
    let cover_image = extract_xml_tag(content, "thumb")
        .or_else(|| extract_xml_tag(content, "poster"));

    let mut tags = Vec::new();
    // AVDC NFO 常見為 <tag> 或 <genre>
    for tag_name in ["tag", "genre"] {
        let pattern = format!(r"(?is)<{}>(.*?)</{}>", tag_name, tag_name);
        if let Ok(tag_re) = Regex::new(&pattern) {
            for cap in tag_re.captures_iter(content) {
                if let Some(tag) = cap.get(1) {
                    let value = tag.as_str().trim().to_string();
                    if !value.is_empty() && !tags.iter().any(|t| t == &value) {
                        tags.push(value);
                    }
                }
            }
        }
    }

    let mut actors = Vec::new();
    // (?s) 讓 . 跨行 以解析多行 <actor><name>...</name></actor>
    if let Ok(actor_re) = Regex::new(r"(?is)<actor>.*?<name>(.*?)</name>.*?</actor>") {
        for cap in actor_re.captures_iter(content) {
            if let Some(actor) = cap.get(1) {
                let value = actor.as_str().trim().to_string();
                if !value.is_empty() && !actors.iter().any(|a| a == &value) {
                    actors.push(value);
                }
            }
        }
    }

    ScrapedMetadata {
        title,
        studio,
        release_date,
        summary,
        cover_image,
        tags,
        actors,
        remote_id: None,
        source_key: Some("avdc".to_string()),
    }
}

fn parse_nfo_file(nfo_path: &Path) -> Result<ScrapedMetadata> {
    let content = fs::read_to_string(nfo_path)
        .with_context(|| format!("Failed to read NFO file: {:?}", nfo_path))?;

    let mut metadata = parse_nfo_content(&content);

    // AVDC names the picture without its folder, which is the NFO's
    if !metadata.cover_image.as_deref().is_some_and(is_web_url) {
        let dir = nfo_path.parent().unwrap_or(Path::new(""));
        let named = metadata
            .cover_image
            .take()
            .and_then(|c| Some(dir.join(Path::new(&c).file_name()?)))
            .filter(|p| p.is_file());
        // 如果找不到封面 嘗試在相同目錄查找圖片
        let any_picture = || {
            let paths = fs::read_dir(dir).ok()?.flatten().map(|e| e.path());
            paths.into_iter().find(|p| {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                ["jpg", "jpeg", "png"].contains(&ext.to_lowercase().as_str())
            })
        };
        metadata.cover_image = named
            .or_else(any_picture)
            .map(|p| p.to_string_lossy().into_owned());
    }

    Ok(metadata)
}

pub(crate) fn normalize_stashdb_graphql_url(api_url: &str) -> String {
    let trimmed = api_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://stashdb.org/graphql".to_string();
    }
    // Every request carries the API key, so never go there in the clear
    let url = match trimmed.strip_prefix("http://stashdb.org") {
        Some(rest) => format!("https://stashdb.org{rest}"),
        None => trimmed.to_string(),
    };
    // Custom stash-box hosts expect /graphql too
    if url.contains("/graphql") {
        return url;
    }
    format!("{url}/graphql")
}

fn stashdb_graphql_errors(json: &serde_json::Value) -> Result<(), SourceFailure> {
    if let Some(errors) = json.get("errors").and_then(|e| e.as_array()) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(SourceFailure::new(
                "stashdb",
                format!("StashDB GraphQL errors: {}", msg),
                true,
            ));
        }
    }
    Ok(())
}

fn scene_value_to_scraped(scene: &serde_json::Value) -> ScrapedMetadata {
    let title = scene
        .get("title")
        .and_then(|t| t.as_str())
        .map(|s| s.to_string());
    let studio = scene
        .get("studio")
        .and_then(|s| s.get("name"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string());
    let release_date = scene
        .get("release_date")
        .and_then(|d| d.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| scene.get("date").and_then(|d| d.as_str()).filter(|s| !s.is_empty()))
        .map(|s| s.to_string());
    let summary = scene
        .get("details")
        .and_then(|d| d.as_str())
        .map(|s| s.to_string());
    let cover_image = scene
        .get("images")
        .and_then(|i| i.as_array())
        .and_then(|arr| arr.first())
        .and_then(|img| img.get("url"))
        .and_then(|u| u.as_str())
        .map(|s| s.to_string());
    let remote_id = scene
        .get("id")
        .and_then(|id| id.as_str())
        .map(|s| s.to_string());

    let mut tags = Vec::new();
    if let Some(tags_array) = scene.get("tags").and_then(|t| t.as_array()) {
        for tag in tags_array {
            if let Some(name) = tag.get("name").and_then(|n| n.as_str()) {
                tags.push(name.to_string());
            }
        }
    }

    let mut actors = Vec::new();
    if let Some(performers_array) = scene.get("performers").and_then(|p| p.as_array()) {
        for performer in performers_array {
            let name = performer
                .get("performer")
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
                .or_else(|| performer.get("name").and_then(|n| n.as_str()));
            if let Some(name) = name {
                actors.push(name.to_string());
            }
        }
    }

    ScrapedMetadata {
        title,
        studio,
        release_date,
        summary,
        cover_image,
        tags,
        actors,
        remote_id,
        source_key: Some("stashdb".to_string()),
    }
}

/// Every scene the source knows for the phash, at least one
fn parse_stashdb_graphql_scenes(body: &str) -> Result<Vec<ScrapedMetadata>, SourceFailure> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        SourceFailure::new("stashdb", format!("Failed to parse StashDB GraphQL JSON: {}", e), true)
    })?;
    stashdb_graphql_errors(&json)?;

    let scenes = json
        .pointer("/data/findScenesBySceneFingerprints")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            SourceFailure::new(
                "stashdb",
                "StashDB GraphQL response missing findScenesBySceneFingerprints",
                true,
            )
        })?;

    // Response is [[Scene!]!]! — one group per fingerprint, and we send one
    let group = scenes
        .first()
        .and_then(|group| group.as_array())
        .filter(|group| !group.is_empty())
        .ok_or_else(|| SourceFailure::new("stashdb", "No scene found in StashDB GraphQL", false))?;

    Ok(group.iter().map(scene_value_to_scraped).collect())
}

fn parse_stashdb_graphql_scene_by_id(body: &str) -> Result<ScrapedMetadata, SourceFailure> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        SourceFailure::new("stashdb", format!("Failed to parse StashDB GraphQL JSON: {}", e), true)
    })?;
    stashdb_graphql_errors(&json)?;
    let scene = json
        .pointer("/data/findScene")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            SourceFailure::new("stashdb", "StashDB findScene returned null", false)
        })?;
    Ok(scene_value_to_scraped(scene))
}

async fn stashdb_post(
    settings: &AppSettings,
    probe: &JsonPostProbe,
    body: String,
) -> Result<(u16, String), SourceFailure> {
    let url = normalize_stashdb_graphql_url(&settings.stashdb_url);
    let key = settings.stashdb_api_key.trim();
    if key.is_empty() {
        return Err(SourceFailure::new(
            "stashdb",
            "StashDB API key not configured",
            false,
        )
        .not_asked());
    }
    let headers = vec![("ApiKey".to_string(), key.to_string())];
    wait_for_turn("stashdb", &url, settings.stashdb_source.request_interval_ms).await?;
    let (status, text) = probe(url.clone(), headers, body).await.map_err(|e| {
        let secrets = settings_secrets(settings);
        SourceFailure::new(
            "stashdb",
            format!(
                "StashDB transport error: {}",
                sanitize_error_message(&e, &secrets)
            ),
            true,
        )
    })?;

    if status == 429 {
        // Without a longer wait from the answer itself
        hold_back(&url, None);
    }
    if status == 429 || (500..600).contains(&status) {
        return Err(SourceFailure::new(
            "stashdb",
            format!("StashDB HTTP {} — degrade to next source", status),
            true,
        )
        .with_status(status));
    }
    if !(200..300).contains(&status) {
        return Err(SourceFailure::new(
            "stashdb",
            format!("StashDB HTTP {}", status),
            status == 401 || status == 403 || status == 408,
        )
        .with_status(status));
    }
    Ok((status, text))
}

fn stashdb_candidate(scene: ScrapedMetadata) -> Option<ScrapeCandidate> {
    Some(ScrapeCandidate {
        source_id: scene.remote_id?,
        title: scene.title,
        date: scene.release_date,
        studio: scene.studio,
        performers: scene.actors,
        thumbnail_url: scene.cover_image,
        kind: theporndb::stashdb_kind.to_string(),
        summary: scene.summary,
        tags: scene.tags,
    })
}

/// Send one GraphQL query and return its `data` object
pub(crate) async fn stashdb_graphql(
    settings: &AppSettings,
    probe: &JsonPostProbe,
    query: &str,
    variables: serde_json::Value,
) -> Result<serde_json::Value, SourceFailure> {
    let body = serde_json::json!({ "query": query, "variables": variables }).to_string();
    let (_status, text) = stashdb_post(settings, probe, body).await?;
    let mut json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        SourceFailure::new("stashdb", format!("Failed to parse StashDB GraphQL JSON: {e}"), true)
    })?;
    stashdb_graphql_errors(&json)?;
    Ok(json["data"].take())
}

/// Prefer known StashDB scene id when present (#108); otherwise phash match, which may
/// find several scenes.
pub async fn scrape_with_stashdb_graphql(
    phash: &str,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    known_remote_id: Option<&str>,
) -> Result<Vec<ScrapedMetadata>, SourceFailure> {
    if let Some(id) = known_remote_id.map(str::trim).filter(|s| !s.is_empty()) {
        let body = serde_json::json!({
            "query": stashdb_scene_by_id_query,
            "variables": { "id": id }
        })
        .to_string();
        match stashdb_post(settings, probe, body).await {
            Ok((_status, text)) => match parse_stashdb_graphql_scene_by_id(&text) {
                Ok(meta) => return Ok(vec![meta]),
                Err(e) => {
                    // Fall through to phash rematch when id lookup misses
                    eprintln!("StashDB id lookup failed, falling back to phash: {}", e.message);
                }
            },
            Err(e) if e.http_status == Some(429) || e.retryable_degrade => return Err(e),
            Err(e) => {
                eprintln!("StashDB id lookup transport failed, falling back to phash: {}", e.message);
            }
        }
    }

    let hash = phash.trim();
    if hash.is_empty() {
        return Err(SourceFailure::new(
            "stashdb",
            "StashDB skipped: phash not available",
            false,
        )
        .not_asked());
    }

    let variables = serde_json::json!({
        "fingerprints": [[{
            "hash": hash,
            "algorithm": "PHASH"
        }]]
    });
    let body = serde_json::json!({
        "query": stashdb_phash_query,
        "variables": variables
    })
    .to_string();

    let (_status, text) = stashdb_post(settings, probe, body).await?;
    parse_stashdb_graphql_scenes(&text)
}

/// 刮削策略：依 Settings 優先序嘗試已啟用來源；429／失敗降級下一來源不中斷。
/// `known_source_ids` is (source, remote_id) pairs already stored for this file.
/// `avdc_work_dir` should be an absolute dir (e.g. `avdc_work_dir(app_data)`); do not rely on cwd (#141 N-b).
pub async fn scrape_metadata(
    file_path: &Path,
    phash: Option<String>,
    settings: &AppSettings,
    known_source_ids: &[(String, String)],
    avdc_work_dir: Option<&Path>,
) -> Result<ScrapeRunResult> {
    let post = reqwest_json_post_probe(Duration::from_secs(20))
        .map_err(|e| anyhow::anyhow!(e))?;
    let get = reqwest_json_get_probe(Duration::from_secs(20))
        .map_err(|e| anyhow::anyhow!(e))?;
    scrape_metadata_with_probes(
        file_path,
        phash,
        settings,
        known_source_ids,
        &post,
        &get,
        avdc_work_dir,
    )
    .await
}

pub async fn scrape_metadata_with_probes(
    file_path: &Path,
    phash: Option<String>,
    settings: &AppSettings,
    known_source_ids: &[(String, String)],
    post_probe: &JsonPostProbe,
    get_probe: &JsonGetProbe,
    avdc_work_dir: Option<&Path>,
) -> Result<ScrapeRunResult> {
    let mut errors: Vec<String> = Vec::new();
    // Defer multi-match choice so later sources (AVDC / StashDB) can still win.
    let mut deferred_choice: Option<(String, Vec<ScrapeCandidate>)> = None;
    let order = settings.ordered_enabled_sources();
    if !settings.has_usable_source() {
        return Err(ScrapeFailed {
            message: no_source_set_up.to_string(),
            no_answer: true,
        }
        .into());
    }
    let mut no_answer = true;

    // Whether a source has what it needs to be asked about this file
    let can_ask = |source: &str| {
        settings.source_is_set_up(source)
            && (source != "stashdb"
                || phash.as_deref().is_some_and(|hash| !hash.trim().is_empty())
                || known_source_ids.iter().any(|(source, _)| source == "stashdb"))
    };

    let is_paused = |source: &str| match source {
        "stashdb" => is_closed(&normalize_stashdb_graphql_url(&settings.stashdb_url)),
        "theporndb" => is_closed(&theporndb::base_url(settings)),
        _ => false,
    };

    for (idx, source) in order.iter().enumerate() {
        // Do not wait for a source that refuses while another one can answer now
        let mut later = order[idx + 1..].iter();
        if is_paused(source) && later.any(|next| can_ask(next) && !is_paused(next)) {
            let msg = still_refusing(source).log_line();
            eprintln!("{}", msg);
            errors.push(msg);
            continue;
        }

        match *source {
            "avdc" => {
                let avdc = {
                    let t = settings.avdc_path.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t)
                    }
                };
                // Without its script nothing runs
                let runs = avdc.is_some_and(|script| Path::new(script).exists());
                if runs {
                    // Never fails: nothing holds AVDC back
                    let interval = settings.avdc_source.request_interval_ms;
                    let _ = wait_for_turn("avdc", "avdc", interval).await;
                }
                match scrape_with_avdc(file_path, avdc, avdc_work_dir).await {
                    Ok(metadata) => {
                        return Ok(ScrapeRunResult::Matched {
                            metadata,
                            source_type: "scraped_avdc".to_string(),
                        })
                    }
                    Err(e) => {
                        let secrets = settings_secrets(settings);
                        let msg = format!(
                            "AV_Data_Capture failed: {}",
                            sanitize_error_message(&format!("{e:#}"), &secrets)
                        );
                        eprintln!("{}", msg);
                        errors.push(msg);
                        // Its output does not tell a network problem from no match
                        no_answer &= !runs;
                    }
                }
            }
            "stashdb" => {
                let known = known_source_ids
                    .iter()
                    .find(|(s, _)| s == "stashdb")
                    .map(|(_, id)| id.as_str());
                let hash = phash.clone().unwrap_or_default();
                if known.is_none() && hash.trim().is_empty() {
                    let msg = "StashDB skipped: phash not available".to_string();
                    eprintln!("{}", msg);
                    errors.push(msg);
                } else {
                    match scrape_with_stashdb_graphql(&hash, settings, post_probe, known).await {
                        Ok(mut found) if found.len() == 1 => {
                            return Ok(ScrapeRunResult::Matched {
                                metadata: found.remove(0),
                                source_type: "scraped_stashdb".to_string(),
                            })
                        }
                        Ok(found) => {
                            eprintln!(
                                "StashDB returned {} scenes; continuing to next source",
                                found.len()
                            );
                            if deferred_choice.is_none() {
                                let candidates =
                                    found.into_iter().filter_map(stashdb_candidate).collect();
                                deferred_choice = Some(("stashdb".to_string(), candidates));
                            }
                        }
                        Err(fail) => {
                            no_answer &= fail.had_no_answer();
                            let secrets = settings_secrets(settings);
                            let msg = sanitize_error_message(&fail.log_line(), &secrets);
                            eprintln!("{}", msg);
                            errors.push(msg);
                            // Always continue to next source on failure / 429
                            continue;
                        }
                    }
                }
            }
            "theporndb" => {
                let known = known_source_ids
                    .iter()
                    .find(|(s, _)| s == "theporndb")
                    .map(|(_, id)| id.as_str());
                let hash = phash.as_deref();
                match theporndb::scrape_with_theporndb(
                    file_path,
                    hash,
                    settings,
                    get_probe,
                    known,
                )
                .await
                {
                    Ok(ThePornDbOutcome::Auto(metadata)) => {
                        return Ok(ScrapeRunResult::Matched {
                            metadata,
                            source_type: "scraped_theporndb".to_string(),
                        })
                    }
                    Ok(ThePornDbOutcome::Candidates(candidates)) => {
                        eprintln!(
                            "ThePornDB returned {} candidates; continuing to next source",
                            candidates.len()
                        );
                        if deferred_choice.is_none() {
                            deferred_choice = Some(("theporndb".to_string(), candidates));
                        }
                        errors.push(
                            "ThePornDB multiple matches; deferred for manual pick if no later source succeeds"
                                .to_string(),
                        );
                        continue;
                    }
                    Err(fail) => {
                        no_answer &= fail.had_no_answer();
                        let secrets = settings_secrets(settings);
                        let msg = sanitize_error_message(&fail.log_line(), &secrets);
                        eprintln!("{}", msg);
                        errors.push(msg);
                        continue;
                    }
                }
            }
            other => {
                errors.push(format!("Unknown scrape source: {}", other));
            }
        }
    }

    if let Some((source, candidates)) = deferred_choice {
        return Ok(ScrapeRunResult::NeedsChoice { source, candidates });
    }

    Err(ScrapeFailed {
        message: format!("All scraping methods failed: {}", errors.join("; ")),
        no_answer,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Answers every request with `response` and hands over what was sent
    fn serve(response: Vec<u8>) -> (u16, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let (mut sent, mut part) = (Vec::new(), [0u8; 4096]);
                loop {
                    let n = stream.read(&mut part).unwrap_or(0);
                    sent.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&sent);
                    // Every body these tests send is one JSON object
                    if n == 0 || (text.contains("\r\n\r\n") && !text.starts_with("POST")) || text.ends_with('}') {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&sent).into_owned());
                let _ = stream.write_all(&response);
            }
        });
        (port, rx)
    }

    fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let length = body.len();
        let head = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        [head.as_bytes(), body].concat()
    }

    fn post(port: u16) -> Result<(u16, String), String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let probe = reqwest_json_post_probe(Duration::from_secs(10)).unwrap();
            let headers = vec![("ApiKey".to_string(), "secret".to_string())];
            probe(format!("http://127.0.0.1:{port}/graphql"), headers, "{}".into()).await
        })
    }

    #[test]
    fn the_api_key_stays_on_the_host_the_user_entered() {
        let (target, received) = serve(answer("200 OK", "", b"{}"));
        let redirect = |host: &str| {
            let to = format!("Location: http://{host}:{target}/graphql\r\n");
            post(serve(answer("307 Temporary Redirect", &to, b"")).0).unwrap()
        };
        assert_eq!(redirect("localhost").0, 307, "another host is not asked");
        assert!(received.try_recv().is_err());
        // Such as http to https on a stash-box of one's own
        assert_eq!(redirect("127.0.0.1").0, 200);
        assert!(received.recv().unwrap().to_lowercase().contains("apikey: secret"));
    }

    #[test]
    fn an_endless_answer_is_cut_off() {
        let (port, _) = serve(answer("200 OK", "", &vec![b' '; 33 << 20]));
        let failed = post(port).map(|(status, _)| status).unwrap_err();
        assert!(failed.contains("32 MB"), "{failed}");
    }

    #[test]
    fn an_answer_is_read_in_its_own_encoding() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let xml = "<?xml version=\"1.0\" encoding='Big5'?><rss>影片</rss>";
        let (big5, ..) = encoding_rs::BIG5.encode(xml);
        let mislabelled = "<?xml version=\"1.0\" encoding=\"utf-16\"?><rss>影片</rss>";
        for (headers, body, want) in [
            ("Content-Type: text/xml\r\n", &big5[..], xml),
            ("Content-Type: text/html; charset=\"big5\"\r\n", &big5[..], xml),
            ("", "影片".as_bytes(), "影片"),
            // Common mistake of .NET feeds: readable as ASCII, so it is not UTF-16
            ("", mislabelled.as_bytes(), mislabelled),
        ] {
            let (port, _) = serve(answer("200 OK", headers, body));
            let get = reqwest_json_get_probe(Duration::from_secs(10)).unwrap();
            let url = format!("http://127.0.0.1:{port}/rss");
            assert_eq!(rt.block_on(get(url, Vec::new())).unwrap().1, want, "{headers}");
        }
    }

    #[test]
    fn parse_nfo_content_extracts_title_tags_and_actors() {
        let nfo = r#"
        <movie>
            <title>Sample Title</title>
            <studio>Demo Studio</studio>
            <maker></maker>
            <releasedate>2024-01-02</releasedate>
            <plot>A short plot</plot>
            <thumb>https://example.test/cover.jpg</thumb>
            <genre>Outdoor</genre>
            <tag>Beach</tag>
            <actor>
                <name>Alice</name>
                <type>Actor</type>
            </actor>
            <actor>
                <name>Bob</name>
            </actor>
        </movie>
        "#;

        let scraped = parse_nfo_content(nfo);
        assert_eq!(scraped.title.as_deref(), Some("Sample Title"));
        assert_eq!(scraped.studio.as_deref(), Some("Demo Studio"));
        assert_eq!(scraped.release_date.as_deref(), Some("2024-01-02"));
        assert_eq!(
            scraped.cover_image.as_deref(),
            Some("https://example.test/cover.jpg")
        );
        assert!(scraped.tags.contains(&"Outdoor".to_string()));
        assert!(scraped.tags.contains(&"Beach".to_string()));
        assert_eq!(scraped.actors, vec!["Alice".to_string(), "Bob".to_string()]);
    }

    #[test]
    fn normalize_stashdb_url_appends_graphql() {
        assert_eq!(
            normalize_stashdb_graphql_url("https://stashdb.org"),
            "https://stashdb.org/graphql"
        );
        assert_eq!(
            normalize_stashdb_graphql_url("https://stashdb.org/graphql"),
            "https://stashdb.org/graphql"
        );
        assert_eq!(
            normalize_stashdb_graphql_url("http://my-box:9999/"),
            "http://my-box:9999/graphql"
        );
    }

    /// The API key goes along with every request
    #[test]
    fn stashdb_itself_is_never_reached_without_https() {
        for url in ["http://stashdb.org", "http://stashdb.org/", "http://stashdb.org/graphql"] {
            assert_eq!(
                normalize_stashdb_graphql_url(url),
                "https://stashdb.org/graphql",
                "{url}"
            );
        }
    }

    #[test]
    fn parse_graphql_scene_reads_nested_performers_and_id() {
        let body = r#"{
          "data": {
            "findScenesBySceneFingerprints": [[
              {
                "id": "scene-1",
                "title": "Graph Title",
                "details": "Details",
                "date": "2022-03-04",
                "studio": {"name": "StudioG"},
                "tags": [{"name": "TagA"}],
                "performers": [{"performer": {"name": "Pat"}}],
                "images": [{"url": "https://img.test/c.jpg"}]
              }
            ]]
          }
        }"#;
        let scraped = parse_stashdb_graphql_scenes(body).unwrap().remove(0);
        assert_eq!(scraped.remote_id.as_deref(), Some("scene-1"));
        assert_eq!(scraped.title.as_deref(), Some("Graph Title"));
        assert_eq!(scraped.release_date.as_deref(), Some("2022-03-04"));
        assert_eq!(scraped.actors, vec!["Pat".to_string()]);
        assert_eq!(scraped.cover_image.as_deref(), Some("https://img.test/c.jpg"));
    }

    #[test]
    fn parse_graphql_scene_prefers_release_date_over_deprecated_date() {
        let both = r#"{
          "data": {
            "findScenesBySceneFingerprints": [[
              {
                "id": "scene-2",
                "title": "T",
                "details": null,
                "release_date": "2024-05-06",
                "date": "1999-01-01",
                "studio": null,
                "tags": [],
                "performers": [],
                "images": []
              }
            ]]
          }
        }"#;
        let scraped = parse_stashdb_graphql_scenes(both).unwrap().remove(0);
        assert_eq!(scraped.release_date.as_deref(), Some("2024-05-06"));

        let only_date = r#"{
          "data": {
            "findScenesBySceneFingerprints": [[
              {
                "id": "scene-3",
                "title": "T",
                "details": null,
                "release_date": null,
                "date": "2021-02-03",
                "studio": null,
                "tags": [],
                "performers": [],
                "images": []
              }
            ]]
          }
        }"#;
        let scraped = parse_stashdb_graphql_scenes(only_date).unwrap().remove(0);
        assert_eq!(scraped.release_date.as_deref(), Some("2021-02-03"));
    }

    #[test]
    fn stashdb_429_degrades_to_next_source_without_aborting_batch_semantics() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let calls = Arc::new(Mutex::new(0u32));
        let calls_clone = Arc::clone(&calls);
        let probe: JsonPostProbe = Box::new(move |_url, _headers, _body| {
            let calls = Arc::clone(&calls_clone);
            Box::pin(async move {
                *calls.lock().unwrap() += 1;
                Ok((429u16, "rate limited".to_string()))
            })
        });

        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = false;
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 2;
        settings.stashdb_source.enabled = true;
        settings.stashdb_source.priority = 1;
        settings.stashdb_api_key = "k".to_string();
        // Other tests must not wait for this refusal
        settings.stashdb_url = "https://refuses.test".to_string();
        settings.stashdb_source.request_interval_ms = 0;
        settings.theporndb_source.request_interval_ms = 0;

        let get_calls = Arc::new(Mutex::new(0u32));
        let get_calls_c = Arc::clone(&get_calls);
        let get_probe: JsonGetProbe = Box::new(move |_url, _headers| {
            let get_calls = Arc::clone(&get_calls_c);
            Box::pin(async move {
                *get_calls.lock().unwrap() += 1;
                Ok((401u16, "nope".to_string(), None))
            })
        });

        let path = PathBuf::from("/tmp/does-not-matter.mp4");
        settings.theporndb_api_token = "tpdb".to_string();
        let err = rt
            .block_on(scrape_metadata_with_probes(
                &path,
                Some("0123456789abcdef".to_string()),
                &settings,
                &[],
                &probe,
                &get_probe,
                None,
            ))
            .unwrap_err()
            .to_string();

        assert!(err.contains("StashDB"));
        assert!(err.contains("ThePornDB"));
        assert_eq!(*calls.lock().unwrap(), 1);
        assert_eq!(*get_calls.lock().unwrap(), 1);
        // Batch semantics: failure returns Err for this file only; caller continues next file
        assert!(!err.contains("abort"));
        assert!(!err.contains("tpdb"));
    }

    #[test]
    fn stashdb_graphql_success_from_mock_probe() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let body = r#"{
          "data": {
            "findScenesBySceneFingerprints": [[
              {
                "id": "abc",
                "title": "Ok",
                "details": null,
                "date": null,
                "studio": null,
                "tags": [],
                "performers": [],
                "images": []
              }
            ]]
          }
        }"#;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_c = Arc::clone(&captured);
        let probe: JsonPostProbe = Box::new(move |url, headers, req_body| {
            let captured = Arc::clone(&captured_c);
            let body = body.to_string();
            Box::pin(async move {
                captured.lock().unwrap().push((url, headers, req_body));
                Ok((200u16, body))
            })
        });

        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = false;
        settings.theporndb_source.enabled = false;
        settings.stashdb_api_key = "secret-api".to_string();
        settings.stashdb_url = "https://stashdb.org".to_string();
        settings.stashdb_source.request_interval_ms = 0;

        let get_probe: JsonGetProbe = Box::new(|_u, _h| {
            Box::pin(async move { Err("get unused".to_string()) })
        });
        let path = PathBuf::from("/tmp/x.mp4");
        let run = rt
            .block_on(scrape_metadata_with_probes(
                &path,
                Some("0123456789abcdef".to_string()),
                &settings,
                &[],
                &probe,
                &get_probe,
                None,
            ))
            .unwrap();
        let ScrapeRunResult::Matched { metadata: meta, source_type: source } = run else {
            panic!("expected matched");
        };
        assert_eq!(source, "scraped_stashdb");
        assert_eq!(meta.title.as_deref(), Some("Ok"));
        assert_eq!(meta.remote_id.as_deref(), Some("abc"));

        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].0, "https://stashdb.org/graphql");
        assert!(captured[0]
            .1
            .iter()
            .any(|(k, v)| k == "ApiKey" && v == "secret-api"));
        assert!(!captured[0].2.contains("/api/v1/scenes"));
        assert!(captured[0].2.contains("findScenesBySceneFingerprints"));
        assert!(captured[0].2.contains("PHASH"));
    }

    #[test]
    fn stashdb_prefers_known_remote_id_over_phash() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let body = r#"{
          "data": {
            "findScene": {
              "id": "known-id",
              "title": "By Id",
              "details": null,
              "date": null,
              "studio": null,
              "tags": [],
              "performers": [],
              "images": []
            }
          }
        }"#;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_c = Arc::clone(&captured);
        let probe: JsonPostProbe = Box::new(move |_url, _headers, req_body| {
            let captured = Arc::clone(&captured_c);
            let body = body.to_string();
            Box::pin(async move {
                captured.lock().unwrap().push(req_body);
                Ok((200u16, body))
            })
        });
        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = false;
        settings.theporndb_source.enabled = false;
        settings.stashdb_api_key = "k".to_string();
        settings.stashdb_source.request_interval_ms = 0;
        let get_probe: JsonGetProbe = Box::new(|_u, _h| {
            Box::pin(async move { Err("get unused".to_string()) })
        });
        let path = PathBuf::from("/tmp/x.mp4");
        let known = vec![("stashdb".to_string(), "known-id".to_string())];
        let run = rt
            .block_on(scrape_metadata_with_probes(
                &path,
                Some("0123456789abcdef".to_string()),
                &settings,
                &known,
                &probe,
                &get_probe,
                None,
            ))
            .unwrap();
        let ScrapeRunResult::Matched { metadata: meta, .. } = run else {
            panic!("expected matched");
        };
        assert_eq!(meta.title.as_deref(), Some("By Id"));
        assert_eq!(meta.remote_id.as_deref(), Some("known-id"));
        let req = &captured.lock().unwrap()[0];
        assert!(req.contains("FindSceneById") || req.contains("findScene"));
        assert!(!req.contains("findScenesBySceneFingerprints"));
    }

    fn stashdb_only(url: &str, interval_ms: u64) -> AppSettings {
        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = false;
        settings.theporndb_source.enabled = false;
        settings.stashdb_api_key = "k".into();
        settings.stashdb_url = url.into();
        settings.stashdb_source.request_interval_ms = interval_ms;
        settings
    }

    fn scrape_by_phash(settings: &AppSettings, post: &JsonPostProbe) -> Result<ScrapeRunResult> {
        let get: JsonGetProbe = Box::new(|_, _| Box::pin(async { Err("unused".to_string()) }));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let hash = Some("0123456789abcdef".to_string());
        rt.block_on(scrape_metadata_with_probes(
            Path::new("/tmp/x.mp4"),
            hash,
            settings,
            &[],
            post,
            &get,
            None,
        ))
    }

    #[test]
    fn several_stashdb_scenes_for_one_phash_are_the_users_choice() {
        let post: JsonPostProbe = Box::new(|_, _, _| {
            let body = r#"{"data":{"findScenesBySceneFingerprints":[[
                {"id":"a","title":"One","release_date":"2020-01-01","studio":{"name":"S"},
                 "performers":[{"performer":{"name":"X"}}],"images":[{"url":"https://t/a.jpg"}]},
                {"id":"b","title":"Two"}
            ]]}}"#;
            Box::pin(async move { Ok((200, body.to_string())) })
        });
        let settings = stashdb_only("https://several.test", 0);
        let run = scrape_by_phash(&settings, &post).unwrap();
        let ScrapeRunResult::NeedsChoice { source, candidates } = run else {
            panic!("the first scene must not be applied");
        };
        assert_eq!(source, "stashdb");
        let ids: Vec<_> = candidates.iter().map(|c| c.source_id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(candidates[0].kind, "stashdb");
        assert_eq!(candidates[0].performers, ["X"]);
        assert_eq!(candidates[0].thumbnail_url.as_deref(), Some("https://t/a.jpg"));
    }

    #[test]
    fn files_scraped_side_by_side_share_the_request_interval() {
        let started = std::time::Instant::now();
        let asked: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let jobs: Vec<_> = (0..3)
            .map(|_| {
                let asked = Arc::clone(&asked);
                std::thread::spawn(move || {
                    let post: JsonPostProbe = Box::new(move |_, _, _| {
                        asked.lock().unwrap().push(started.elapsed());
                        Box::pin(async { Ok((500, String::new())) })
                    });
                    let _ = scrape_by_phash(&stashdb_only("https://interval.test", 200), &post);
                })
            })
            .collect();
        jobs.into_iter().for_each(|job| job.join().unwrap());
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 3);
        assert!(asked[1] >= Duration::from_millis(200), "{asked:?}");
        assert!(asked[2] >= Duration::from_millis(400), "{asked:?}");
    }

    /// A new installation with only a StashDB key: the wait for AVDC used to slow it down
    #[test]
    fn two_workers_keep_the_interval_and_sources_not_set_up_take_no_turn() {
        let source = "https://two-workers.test";
        let mut settings = AppSettings::default();
        settings.stashdb_url = source.to_string();
        settings.stashdb_api_key = "key".to_string();
        settings.stashdb_source.request_interval_ms = 150;
        assert!(settings.avdc_source.enabled && settings.avdc_path.is_empty());
        settings.avdc_source.request_interval_ms = 60_000;
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.request_interval_ms = 60_000;
        settings.theporndb_url = "https://no-turn-taken.test".to_string();
        let asked: Arc<Mutex<Vec<Instant>>> = Arc::default();
        let scrape = |settings: &AppSettings| {
            let asked = Arc::clone(&asked);
            let post: JsonPostProbe = Box::new(move |_, _, _| {
                asked.lock().unwrap().push(Instant::now());
                Box::pin(async { Ok((500, String::new())) })
            });
            let get: JsonGetProbe =
                Box::new(|_, _| Box::pin(async { Ok((404, String::new(), None)) }));
            let run = scrape_metadata_with_probes(
                Path::new("/videos/clip.mp4"),
                Some("abcd".to_string()),
                settings,
                &[],
                &post,
                &get,
                None,
            );
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async { tokio::time::timeout(Duration::from_secs(20), run).await })
                .expect("waited for a source that is not set up")
                .expect_err("no match")
        };
        let started = Instant::now();
        std::thread::scope(|workers| {
            for _ in 0..2 {
                workers.spawn(|| (0..3).for_each(|_| drop(scrape(&settings))));
            }
        });
        let times = asked.lock().unwrap().clone();
        assert_eq!(times.len(), 6);
        for (n, at) in times.iter().enumerate() {
            let since = at.duration_since(started);
            assert!(since >= Duration::from_millis(150 * n as u64), "{n}: {since:?}");
        }
        // Its first turn is still free: it has booked nothing for the next minute
        settings.theporndb_source.request_interval_ms = 0;
        settings.theporndb_api_token = "token".to_string();
        scrape(&settings);
    }

    #[test]
    fn after_a_refusal_the_next_file_waits_as_long_as_the_source_asked() {
        let refusal = answer("429 Too Many Requests", "Retry-After: 3\r\n", b"");
        let (port, received) = serve(refusal);
        let mut settings = stashdb_only(&format!("http://127.0.0.1:{port}"), 0);
        // On by default, but without its path it cannot take over
        settings.avdc_source.enabled = true;
        settings.avdc_source.priority = 9;
        let post = reqwest_json_post_probe(Duration::from_secs(10)).unwrap();
        let started = std::time::Instant::now();
        scrape_by_phash(&settings, &post).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2), "the refused file does not wait");
        scrape_by_phash(&settings, &post).unwrap_err();
        assert!(started.elapsed() >= Duration::from_secs(3), "{:?}", started.elapsed());
        assert_eq!(received.try_iter().count(), 2);
    }

    #[test]
    fn a_scrape_waits_for_one_refusal_only() {
        let source = "https://refuses-again.test";
        hold_back(source, Some(1));
        let started = Instant::now();
        let waiting = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(wait_for_turn("stashdb", source, 0))
        });
        std::thread::sleep(Duration::from_millis(200));
        hold_back(source, Some(30));
        let failed = waiting.join().unwrap().unwrap_err();
        assert_eq!((failed.http_status, failed.retryable_degrade), (Some(429), true));
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    }

    #[test]
    fn with_every_source_paused_the_first_one_is_still_asked() {
        let mut settings = stashdb_only("https://back-soon.test", 0);
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 9;
        settings.theporndb_url = "https://back-late.test".into();
        settings.theporndb_api_token = "tok".into();
        hold_back("https://back-soon.test/graphql", Some(3));
        hold_back("https://back-late.test", Some(20));
        let post: JsonPostProbe = Box::new(|_, _, _| {
            let body = r#"{"data":{"findScenesBySceneFingerprints":[[{"id":"a","title":"One"}]]}}"#;
            Box::pin(async move { Ok((200, body.to_string())) })
        });
        let run = scrape_by_phash(&settings, &post).unwrap();
        assert!(matches!(run, ScrapeRunResult::Matched { .. }));
    }

    #[test]
    fn a_source_that_keeps_refusing_does_not_hold_up_the_next_one() {
        let refusal = answer("429 Too Many Requests", "Retry-After: 20\r\n", b"");
        let (port, _received) = serve(refusal);
        let mut settings = stashdb_only(&format!("http://127.0.0.1:{port}"), 0);
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 9;
        settings.theporndb_source.request_interval_ms = 0;
        settings.theporndb_url = "https://takes-over.test".into();
        settings.theporndb_api_token = "tok".into();
        let started = Instant::now();
        std::thread::scope(|jobs| {
            for _ in 0..2 {
                jobs.spawn(|| {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    let post = reqwest_json_post_probe(Duration::from_secs(10)).unwrap();
                    let get: JsonGetProbe = Box::new(|_, _| {
                        let body = r#"{"data":[{"id":"a","title":"One"}]}"#.to_string();
                        Box::pin(async move { Ok((200, body, None)) })
                    });
                    for _ in 0..4 {
                        let run = rt.block_on(scrape_metadata_with_probes(
                            Path::new("/tmp/beach.mp4"),
                            Some("0123456789abcdef".to_string()),
                            &settings,
                            &[],
                            &post,
                            &get,
                            None,
                        ));
                        let ScrapeRunResult::Matched { source_type, .. } = run.unwrap() else {
                            panic!("one hit");
                        };
                        assert_eq!(source_type, "scraped_theporndb");
                    }
                });
            }
        });
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    }

    #[test]
    fn theporndb_multiple_results_surface_needs_choice() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let body = r#"{"data":[
            {"id":"a","title":"One","date":"2020-01-01","site":{"name":"S"},"performers":[],"poster":"https://t/a.jpg"},
            {"id":"b","title":"Two","date":"2020-02-02","site":{"name":"S"},"performers":[{"name":"X"}],"poster":"https://t/b.jpg"}
        ]}"#;
        let get_probe: JsonGetProbe = Box::new(move |_url, _headers| {
            let body = body.to_string();
            Box::pin(async move { Ok((200u16, body, None)) })
        });
        let post_probe: JsonPostProbe = Box::new(|_u, _h, _b| {
            Box::pin(async move { Err("post unused".to_string()) })
        });
        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = false;
        settings.stashdb_source.enabled = false;
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        let run = rt
            .block_on(scrape_metadata_with_probes(
                Path::new("/tmp/beach.mp4"),
                None,
                &settings,
                &[],
                &post_probe,
                &get_probe,
                None,
            ))
            .unwrap();
        match run {
            ScrapeRunResult::NeedsChoice { source, candidates } => {
                assert_eq!(source, "theporndb");
                assert_eq!(candidates.len(), 2);
            }
            _ => panic!("expected needs choice"),
        }
    }

    #[test]
    fn theporndb_multi_continues_and_avdc_wins_for_pipeline_order() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().expect("tempdir");

        // Explicit work_dir — no set_current_dir / PATH mutation (S5)
        let video = dir.path().join("clip.mp4");
        fs::write(&video, b"fake").expect("video");
        let avdc = dir.path().join("fake_avdc.py");
        fs::write(
            &avdc,
            r#"#!/usr/bin/env python3
import pathlib, sys
src = pathlib.Path(sys.argv[1])
stem = src.stem
out = pathlib.Path("JAV_output") / stem
out.mkdir(parents=True, exist_ok=True)
(out / f"{stem}.nfo").write_text(
    "<movie><title>FromAVDC</title><studio>AV</studio></movie>",
    encoding="utf-8",
)
"#,
        )
        .expect("avdc script");

        let body = r#"{"data":[
            {"id":"a","title":"One","date":"2020-01-01","site":{"name":"S"},"performers":[],"poster":"https://t/a.jpg"},
            {"id":"b","title":"Two","date":"2020-02-02","site":{"name":"S"},"performers":[{"name":"X"}],"poster":"https://t/b.jpg"}
        ]}"#;
        let get_probe: JsonGetProbe = Box::new(move |_url, _headers| {
            let body = body.to_string();
            Box::pin(async move { Ok((200u16, body, None)) })
        });
        let post_probe: JsonPostProbe =
            Box::new(|_u, _h, _b| Box::pin(async move { Err("post unused".to_string()) }));

        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 1;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        settings.avdc_source.enabled = true;
        settings.avdc_source.priority = 2;
        settings.avdc_source.request_interval_ms = 0;
        settings.avdc_path = avdc.to_string_lossy().to_string();
        settings.stashdb_source.enabled = false;

        // Direct AVDC call with absolute work_dir; TPDB multi is covered by probes path below
        let avdc_meta = rt
            .block_on(scrape_with_avdc(
                &video,
                Some(avdc.to_str().expect("utf8")),
                Some(dir.path()),
            ))
            .expect("avdc scrape");
        assert_eq!(avdc_meta.title.as_deref(), Some("FromAVDC"));

        let run = rt
            .block_on(scrape_metadata_with_probes(
                &video,
                None,
                &settings,
                &[],
                &post_probe,
                &get_probe,
                Some(dir.path()),
            ))
            .expect("scrape should succeed via AVDC");
        match run {
            ScrapeRunResult::Matched {
                metadata,
                source_type,
            } => {
                assert_eq!(source_type, "scraped_avdc");
                assert_eq!(metadata.title.as_deref(), Some("FromAVDC"));
            }
            other => panic!("expected AVDC match, got {:?}", other),
        }
    }

    #[test]
    fn a_stuck_avdc_is_stopped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("stuck.py");
        fs::write(&script, "import time\ntime.sleep(8)\n").unwrap();
        let started = std::time::Instant::now();
        let err = run_avdc(
            &script,
            &dir.path().join("a.mp4"),
            dir.path(),
            Duration::from_secs(1),
        )
        .expect_err("must give up");
        assert!(format!("{err:#}").contains("timed out"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(6));
    }

    /// The real tool moves and renames the video it is given, names pictures without
    /// their folder and waits for Enter at the end
    #[test]
    fn avdc_leaves_the_video_alone_and_its_cover_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("avdc.py");
        fs::write(
            &script,
            r#"
import os, shutil, sys
src = sys.argv[1]
if "unknown" in src:
    os.makedirs("failed", exist_ok=True)
    shutil.move(src, "failed/")
else:
    out = "JAV_output/Actor/ABC-123"
    os.makedirs(out)
    for kind in ("fanart", "poster", "thumb"):
        with open(f"{out}/ABC-123-{kind}.jpg", "w") as f:
            f.write(kind)
    with open(f"{out}/ABC-123.nfo", "w", encoding="utf-8") as f:
        f.write("<movie><title>" + open("config.ini").read() + "</title>"
                "<studio>S1+</studio><poster>ABC-123-poster.jpg</poster>"
                "<thumb>ABC-123-thumb.jpg</thumb><maker>S1</maker></movie>")
    os.rename(src, f"{out}/ABC-123.mp4")
input("Press enter key exit")
"#,
        )
        .unwrap();
        let work_dir = dir.path().join("avdc");
        fs::create_dir(&work_dir).unwrap();
        fs::write(work_dir.join("config.ini"), "from config").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let scrape = |name: &str| {
            let video = dir.path().join(name);
            fs::write(&video, name).unwrap();
            let result = rt.block_on(scrape_with_avdc(&video, script.to_str(), Some(&work_dir)));
            assert_eq!(fs::read_to_string(&video).unwrap(), name, "the video stays");
            let left: Vec<_> = fs::read_dir(&work_dir).unwrap().flatten().collect();
            assert_eq!(left.len(), 1, "only config.ini: {left:?}");
            result
        };

        let found = scrape("hhd800.com@abc00123.mp4").expect("scrape");
        assert_eq!(found.title.as_deref(), Some("from config"));
        assert_eq!(found.studio.as_deref(), Some("S1"));
        let cover = PathBuf::from(found.cover_image.expect("cover"));
        assert_eq!(cover.parent(), Some(dir.path().join("covers").as_path()));
        assert_eq!(fs::read_to_string(&cover).unwrap(), "thumb");

        // Not found now, whatever an earlier run found for the same number
        let error = format!("{:#}", scrape("unknown ABC-123.mp4").unwrap_err());
        assert!(error.contains("NFO") && !error.contains("EOF"), "{error}");
    }

    #[test]
    fn avdc_work_dir_joins_under_app_data() {
        let root = PathBuf::from("/tmp/idam-appdata");
        let dir = avdc_work_dir(&root);
        assert_eq!(dir, root.join("avdc"));
    }

    /// A missing key or an outage says nothing about the video
    #[tokio::test]
    async fn a_failed_scrape_tells_no_answer_from_no_match() {
        let post = |status: u16, body: &'static str| -> JsonPostProbe {
            Box::new(move |_, _, _| Box::pin(async move { Ok((status, body.to_string())) }))
        };
        let get: JsonGetProbe = Box::new(|url, _| {
            let unknown = url.starts_with("http://knows-nothing.test");
            Box::pin(async move {
                if unknown { Ok((404, String::new(), None)) } else { Err("offline".to_string()) }
            })
        });
        let mut with_key = AppSettings {
            stashdb_api_key: "key".to_string(),
            ..AppSettings::default()
        };
        with_key.avdc_source.request_interval_ms = 0;
        with_key.stashdb_source.request_interval_ms = 0;
        let mut without_key = with_key.clone();
        without_key.stashdb_api_key.clear();
        let mut other_down = with_key.clone();
        other_down.theporndb_source.enabled = true;
        other_down.theporndb_api_token = "token".to_string();
        other_down.theporndb_source.request_interval_ms = 0;
        let mut only_theporndb = other_down.clone();
        only_theporndb.stashdb_source.enabled = false;
        only_theporndb.theporndb_url = "http://knows-nothing.test".to_string();
        let mut nothing_on = with_key.clone();
        nothing_on.avdc_source.enabled = false;
        nothing_on.stashdb_source.enabled = false;
        let nothing_found = r#"{"data":{"findScenesBySceneFingerprints":[[]]}}"#;
        for (label, settings, status, body, no_answer) in [
            ("not set up", &without_key, 200, "", true),
            ("no source on", &nothing_on, 200, "", true),
            ("busy", &with_key, 429, "", true),
            ("wrong key", &with_key, 401, "", true),
            ("server error", &with_key, 503, "", true),
            ("wrong address", &with_key, 404, "", true),
            ("wrong request", &with_key, 400, "", true),
            ("another host", &with_key, 302, "", true),
            ("no match at ThePornDB", &only_theporndb, 200, "", false),
            ("no match", &with_key, 200, nothing_found, false),
            ("no match, other source down", &other_down, 200, nothing_found, false),
        ] {
            // A refusal is remembered by address, also for other tests
            let mut settings = settings.clone();
            settings.stashdb_url = format!("https://case-{}.test", label.replace([' ', ','], "-"));
            let error = scrape_metadata_with_probes(
                Path::new("/videos/clip.mp4"),
                Some("abcd".to_string()),
                &settings,
                &[],
                &post(status, body),
                &get,
                None,
            )
            .await
            .expect_err(label);
            let failed = error.downcast_ref::<ScrapeFailed>().expect(label);
            assert_eq!(failed.no_answer, no_answer, "{label}: {failed}");
        }
    }

    /// Nobody was asked, so there is nothing to wait for and nothing to say about the video
    #[tokio::test]
    async fn sources_that_are_not_asked_cost_no_time() {
        let post: JsonPostProbe = Box::new(|_, _, _| Box::pin(async { panic!("not set up") }));
        let get: JsonGetProbe = Box::new(|_, _| Box::pin(async { Ok((404, String::new(), None)) }));
        let mut settings = AppSettings::default();
        settings.avdc_source.request_interval_ms = 60_000;
        settings.stashdb_source.request_interval_ms = 60_000;
        settings.theporndb_source.request_interval_ms = 0;
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 99;
        let scrape = |settings: AppSettings, phash: Option<String>| {
            let (post, get) = (&post, &get);
            async move {
                let video = Path::new("/videos/clip.mp4");
                let run =
                    scrape_metadata_with_probes(video, phash, &settings, &[], post, get, None);
                let error = tokio::time::timeout(Duration::from_secs(5), run)
                    .await
                    .expect("no waiting")
                    .expect_err("no match");
                error.downcast::<ScrapeFailed>().unwrap()
            }
        };
        let hash = Some("abcd".to_string());
        let nothing_set_up = scrape(settings.clone(), hash.clone()).await;
        assert_eq!(nothing_set_up.to_string(), no_source_set_up);
        assert!(nothing_set_up.no_answer);

        // A key alone is not enough, and the message says so
        settings.theporndb_source.enabled = false;
        settings.theporndb_api_token = "token".to_string();
        let not_enabled = scrape(settings.clone(), hash.clone()).await.to_string();
        assert!(not_enabled.contains("開啟至少一個來源"), "{not_enabled}");
        settings.theporndb_source.enabled = true;
        assert!(!scrape(settings.clone(), hash).await.no_answer, "ThePornDB had no match");

        // StashDB needs the phash, which this video does not have yet
        settings.stashdb_api_key = "key".to_string();
        assert!(!scrape(settings.clone(), None).await.no_answer);
        settings.theporndb_source.enabled = false;
        assert!(scrape(settings, None).await.no_answer);
    }
}
