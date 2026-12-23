use crate::metadata_merge::{origin_from_scrape_source, ScrapeMergeInput};
use crate::number_rules::NumberRule;
use crate::settings::{sanitize_error_message, settings_secrets, AppSettings};
use crate::theporndb::{
    self, reqwest_json_get_probe, JsonGetProbe, ScrapeCandidate, ThePornDbOutcome,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::fs;
use std::time::Duration;
use regex::Regex;
use walkdir::WalkDir;

/// Result of trying enabled scrape sources in priority order.
#[derive(Debug, Clone)]
pub enum ScrapeRunResult {
    Matched {
        metadata: ScrapedMetadata,
        source_type: String,
    },
    /// Multiple ThePornDB hits — UI must pick one before merge write (#103).
    NeedsChoice {
        /// Scrape source key (currently theporndb)
        source: String,
        candidates: Vec<ScrapeCandidate>,
    },
}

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
    pub http_status: Option<u16>,
}

impl SourceFailure {
    pub(crate) fn new(source: &str, message: impl Into<String>, retryable_degrade: bool) -> Self {
        Self {
            source: source.to_string(),
            message: message.into(),
            retryable_degrade,
            http_status: None,
        }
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

pub fn reqwest_json_post_probe(timeout: Duration) -> Result<JsonPostProbe, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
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
            let text = resp.text().await.map_err(|e| e.to_string())?;
            Ok((status, text))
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
/// `work_dir` is where AVDC writes relative `JAV_output` (and where python runs).
/// Pass an absolute directory (prefer `avdc_work_dir(app_data)`); None falls back to cwd.
pub async fn scrape_with_avdc(
    file_path: &Path,
    avdc_path: Option<&str>,
    work_dir: Option<&Path>,
    number_rules: &[NumberRule],
) -> Result<ScrapedMetadata> {
    // 確定 AV_Data_Capture 路徑 尚未設定時不猜測 由呼叫端從 Settings 提供
    let avdc_script = avdc_path
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("AV_Data_Capture path not configured"))?;

    let cwd = resolve_avdc_work_dir(file_path, work_dir);

    run_avdc(&avdc_script, file_path, &cwd, avdc_timeout)?;

    // Absolute JAV_output under the chosen work dir (S5)
    let output_dir = cwd.join("JAV_output");
    let file_stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");

    // 查找對應的 NFO 檔案
    let nfo_path = find_nfo_file(&output_dir, file_stem, number_rules)?;

    // 解析 NFO 檔案
    let mut metadata = parse_nfo_file(&nfo_path)?;
    metadata.source_key = Some("avdc".to_string());
    Ok(metadata)
}

/// 執行 AV_Data_Capture in an explicit work dir so relative JAV_output is stable
fn run_avdc(script: &Path, file_path: &Path, cwd: &Path, timeout: Duration) -> Result<()> {
    let mut cmd = Command::new(python_bin());
    cmd.arg(script)
        .arg(file_path)
        .arg("-a") // 自動退出
        .current_dir(cwd);
    let output = crate::ffmpeg::run_with_timeout(cmd, timeout)
        .with_context(|| "Failed to execute AV_Data_Capture")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("AV_Data_Capture failed: {}", stderr);
    }
    Ok(())
}

/// Find this video's NFO in AVDC's output, which holds every earlier video too
/// AVDC names files by number, so the stem or the number must match
fn find_nfo_file(output_dir: &Path, file_stem: &str, rules: &[NumberRule]) -> Result<PathBuf> {
    // `abc00123` and `ABC-123` are the same number
    let number_of = |stem: &str| {
        let number = crate::number_rules::extract_number(stem, rules)?;
        let parts: Vec<_> = number.split('-').map(|p| p.trim_start_matches('0')).collect();
        Some(parts.join("-"))
    };
    let wanted = number_of(file_stem);
    let mut same_number = None;
    for entry in WalkDir::new(output_dir).into_iter().flatten() {
        let path = entry.into_path();
        if path.extension().and_then(|e| e.to_str()) != Some("nfo") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem == file_stem {
            return Ok(path);
        }
        if same_number.is_none() && wanted.is_some() && number_of(stem) == wanted {
            same_number = Some(path);
        }
    }
    same_number.with_context(|| format!("NFO file not found for {}", file_stem))
}

fn parse_nfo_content(content: &str) -> ScrapedMetadata {
    let title = extract_xml_tag(content, "title");
    let studio = extract_xml_tag(content, "studio");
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

    // 如果找不到封面 嘗試在相同目錄查找圖片
    if metadata.cover_image.is_none() {
        if let Some(nfo_dir) = nfo_path.parent() {
            if let Ok(entries) = fs::read_dir(nfo_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Some(ext) = path.extension() {
                        let ext_lower = ext.to_str().unwrap_or("").to_lowercase();
                        if ["jpg", "jpeg", "png"].contains(&ext_lower.as_str()) {
                            if let Some(path_str) = path.to_str() {
                                metadata.cover_image = Some(path_str.to_string());
                                break;
                            }
                        }
                    }
                }
            }
        }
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

fn parse_stashdb_graphql_scene(body: &str) -> Result<ScrapedMetadata, SourceFailure> {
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

    // Response is [[Scene!]!]! — take first scene of first fingerprint group
    let scene = scenes
        .first()
        .and_then(|group| group.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| SourceFailure::new("stashdb", "No scene found in StashDB GraphQL", false))?;

    Ok(scene_value_to_scraped(scene))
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
        ));
    }
    let headers = vec![("ApiKey".to_string(), key.to_string())];
    let (status, text) = probe(url, headers, body).await.map_err(|e| {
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

/// Prefer known StashDB scene id when present (#108); otherwise phash match.
pub async fn scrape_with_stashdb_graphql(
    phash: &str,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    known_remote_id: Option<&str>,
) -> Result<ScrapedMetadata, SourceFailure> {
    if let Some(id) = known_remote_id.map(str::trim).filter(|s| !s.is_empty()) {
        let body = serde_json::json!({
            "query": stashdb_scene_by_id_query,
            "variables": { "id": id }
        })
        .to_string();
        match stashdb_post(settings, probe, body).await {
            Ok((_status, text)) => match parse_stashdb_graphql_scene_by_id(&text) {
                Ok(meta) => return Ok(meta),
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
        ));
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
    parse_stashdb_graphql_scene(&text)
}

async fn maybe_wait_interval(ms: u64) {
    if ms == 0 {
        return;
    }
    tokio::time::sleep(Duration::from_millis(ms)).await;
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
    if order.is_empty() {
        anyhow::bail!("No scrape sources enabled");
    }

    for (idx, source) in order.iter().enumerate() {
        if idx > 0 {
            // Use the previous source interval as spacing before the next attempt
            let prev = order[idx - 1];
            let wait_ms = match prev {
                "avdc" => settings.avdc_source.request_interval_ms,
                "stashdb" => settings.stashdb_source.request_interval_ms,
                "theporndb" => settings.theporndb_source.request_interval_ms,
                _ => 0,
            };
            maybe_wait_interval(wait_ms).await;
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
                match scrape_with_avdc(file_path, avdc, avdc_work_dir, &settings.number_rules).await {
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
                        Ok(metadata) => {
                            return Ok(ScrapeRunResult::Matched {
                                metadata,
                                source_type: "scraped_stashdb".to_string(),
                            })
                        }
                        Err(fail) => {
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

    anyhow::bail!("All scraping methods failed: {}", errors.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn parse_nfo_content_extracts_title_tags_and_actors() {
        let nfo = r#"
        <movie>
            <title>Sample Title</title>
            <studio>Demo Studio</studio>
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
        let scraped = parse_stashdb_graphql_scene(body).unwrap();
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
        let scraped = parse_stashdb_graphql_scene(both).unwrap();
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
        let scraped = parse_stashdb_graphql_scene(only_date).unwrap();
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
                &[],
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

    #[test]
    fn nfo_lookup_never_takes_another_videos_nfo() {
        let dir = tempfile::tempdir().expect("tempdir");
        let add = |folder: &str, stem: &str| {
            let folder = dir.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let nfo = folder.join(format!("{stem}.nfo"));
            fs::write(&nfo, "<movie/>").unwrap();
            nfo
        };
        for n in 100..110 {
            add(&format!("OLD-{n}"), &format!("OLD-{n}"));
        }
        let abc = add("ABC-123", "ABC-123");
        let exact = add("zzz", "abc-123-C");
        let find = |stem: &str| find_nfo_file(dir.path(), stem, &[]).ok();

        assert_eq!(find("abc-123-C"), Some(exact));
        // AVDC names the file by its number, not by the video's own name
        fs::remove_dir_all(dir.path().join("zzz")).unwrap();
        for stem in ["hhd800.com@ABC-123", "abc123", "abc00123hd"] {
            assert_eq!(find(stem), Some(abc.clone()), "{stem}");
        }
        assert_eq!(find("XYZ-999"), None);
        assert_eq!(find("holiday"), None);
        // AVDC can be set to sort by any levels, such as actor/number
        let nested = add("Actor/Series/DEF-456", "DEF-456");
        assert_eq!(find("DEF-456"), Some(nested));
    }

    #[test]
    fn avdc_work_dir_joins_under_app_data() {
        let root = PathBuf::from("/tmp/idam-appdata");
        let dir = avdc_work_dir(&root);
        assert_eq!(dir, root.join("avdc"));
    }
}
