//! ThePornDB official REST client (#103).
//! Concepts only from public API docs / community plugins — no AGPL code copied.

use crate::follows::number_key;
use crate::number_rules::NumberFinder;
use crate::scraper::{hold_back, wait_for_turn, ScrapedMetadata, SourceFailure};
use crate::settings::{
    sanitize_error_message, settings_secrets, warn_theporndb_insecure_url_if_needed, AppSettings,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

#[allow(non_upper_case_globals)]
const source_key: &str = "theporndb";

/// `ScrapeCandidate::kind` of a StashDB scene, whose id is stored as it is
#[allow(non_upper_case_globals)]
pub(crate) const stashdb_kind: &str = "stashdb";

#[allow(non_upper_case_globals)]
const remote_id_safe: &str = r"^[A-Za-z0-9_-]+$";

/// GET probe: url, headers → (status, body, retry_after_secs).
pub type JsonGetProbe = Box<
    dyn Fn(
            String,
            Vec<(String, String)>,
        )
            -> Pin<Box<dyn Future<Output = Result<(u16, String, Option<u64>), String>> + Send>>
        + Send
        + Sync,
>;

pub fn reqwest_json_get_probe(timeout: Duration) -> Result<JsonGetProbe, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("無法建立 HTTP 客戶端: {}", e))?;
    Ok(Box::new(move |url, headers| {
        let client = client.clone();
        Box::pin(async move {
            let mut req = client.get(&url);
            for (name, value) in &headers {
                req = req.header(name, value);
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let retry_after = parse_retry_after_header(resp.headers().get("retry-after"));
            let text = read_answer(resp).await?;
            Ok((status, text, retry_after))
        })
    }))
}

/// Far above any real answer: a wrong address must not fill the memory
#[allow(non_upper_case_globals)]
const max_answer_mb: usize = 32;

/// The body as text, in the encoding named by its header or XML declaration
pub(crate) async fn read_answer(mut resp: reqwest::Response) -> Result<String, String> {
    #[allow(non_upper_case_globals)]
    static charset: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:charset|^\s*<\?xml[^>]*\sencoding)\s*=\s*["']?([\w-]+)"#)
            .expect("charset pattern")
    });
    let kind = resp.headers().get("content-type").and_then(|v| v.to_str().ok());
    let kind = kind.unwrap_or_default().to_string();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > max_answer_mb << 20 {
            return Err(format!("回應超過 {max_answer_mb} MB，已停止讀取"));
        }
        body.extend_from_slice(&chunk);
    }
    let start = String::from_utf8_lossy(&body[..body.len().min(200)]);
    let named = |text: &str| {
        encoding_rs::Encoding::for_label(charset.captures(text)?[1].as_bytes())
    };
    let encoding = named(&kind)
        // Only a declaration at the very start counts, not a page that mentions one.
        // It was readable as ASCII, so `utf-16` there is a mistake for UTF-8
        .or_else(|| {
            let declared = start.trim_start().starts_with("<?xml").then(|| named(&start))??;
            Some(declared.output_encoding())
        })
        .unwrap_or(encoding_rs::UTF_8);
    Ok(encoding.decode(&body).0.into_owned())
}

pub(crate) fn parse_retry_after_header(value: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let raw = value?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<u64>().ok()
}

/// Compact candidate for manual pick UI (#103).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScrapeCandidate {
    pub source_id: String,
    pub title: Option<String>,
    pub date: Option<String>,
    pub studio: Option<String>,
    pub performers: Vec<String>,
    pub thumbnail_url: Option<String>,
    /// scenes | jav | stashdb
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum ThePornDbOutcome {
    Auto(ScrapedMetadata),
    Candidates(Vec<ScrapeCandidate>),
}

fn bearer_headers(settings: &AppSettings) -> Result<Vec<(String, String)>, SourceFailure> {
    let token = settings.theporndb_api_token.trim();
    if token.is_empty() {
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB Bearer token not configured",
            false,
        )
        .not_asked());
    }
    Ok(vec![(
        "Authorization".to_string(),
        format!("Bearer {}", token),
    )])
}

pub(crate) fn base_url(settings: &AppSettings) -> String {
    let trimmed = settings.theporndb_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        "https://api.theporndb.net".to_string()
    } else {
        trimmed.to_string()
    }
}

fn redact_msg(settings: &AppSettings, msg: impl AsRef<str>) -> String {
    let secrets = settings_secrets(settings);
    sanitize_error_message(msg.as_ref(), &secrets)
}

async fn get_json(
    settings: &AppSettings,
    probe: &JsonGetProbe,
    url: String,
) -> Result<(u16, String), SourceFailure> {
    // #122: warn before sending Bearer over non-https (localhost exempt)
    warn_theporndb_insecure_url_if_needed(&settings.theporndb_url);
    let headers = bearer_headers(settings)?;
    let source = base_url(settings);
    wait_for_turn(source_key, &source, settings.theporndb_source.request_interval_ms).await?;
    let (status, text, retry_after) = probe(url, headers).await.map_err(|e| {
        SourceFailure::new(
            source_key,
            format!("ThePornDB transport error: {}", redact_msg(settings, e)),
            true,
        )
    })?;

    if status == 429 {
        hold_back(&source, retry_after);
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB HTTP 429 — degrade to next source",
            true,
        )
        .with_status(429));
    }
    if (500..600).contains(&status) {
        return Err(SourceFailure::new(
            source_key,
            format!("ThePornDB HTTP {status} — degrade to next source"),
            true,
        )
        .with_status(status));
    }
    if status == 401 || status == 403 {
        return Err(SourceFailure::new(
            source_key,
            format!("ThePornDB auth failed HTTP {status}"),
            true,
        )
        .with_status(status));
    }
    if status == 408 {
        return Err(
            SourceFailure::new(source_key, "ThePornDB HTTP 408 timeout", true).with_status(408),
        );
    }
    if status == 404 {
        return Ok((status, text));
    }
    if !(200..300).contains(&status) {
        return Err(
            SourceFailure::new(source_key, format!("ThePornDB HTTP {status}"), false)
                .with_status(status),
        );
    }
    Ok((status, text))
}

/// The `data` list of a catalogue query; any other answer is a failure, not an empty list
pub(crate) async fn list(
    settings: &AppSettings,
    probe: &JsonGetProbe,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Vec<serde_json::Value>, SourceFailure> {
    let url = reqwest::Url::parse_with_params(&format!("{}/{path}", base_url(settings)), params)
        .map_err(|_| SourceFailure::new(source_key, "ThePornDB 網址格式不正確", false))?;
    let (status, text) = get_json(settings, probe, url.into()).await?;
    let unreadable =
        || SourceFailure::new(source_key, "ThePornDB 回傳的格式無法辨識", false).with_status(status);
    let mut json: serde_json::Value = serde_json::from_str(&text).map_err(|_| unreadable())?;
    match json["data"].take() {
        serde_json::Value::Array(items) => Ok(items),
        _ => Err(unreadable()),
    }
}

fn json_string<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

fn scene_studio(scene: &serde_json::Value) -> Option<String> {
    scene
        .get("site")
        .and_then(|s| json_string(s, "name"))
        .map(|s| s.to_string())
}

fn scene_performers(scene: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = scene.get("performers").and_then(|p| p.as_array()) else {
        return out;
    };
    for performer in arr {
        let name = json_string(performer, "name")
            .or_else(|| performer.get("parent").and_then(|p| json_string(p, "name")))
            .map(|s| s.to_string());
        if let Some(name) = name {
            if !out.iter().any(|n| n == &name) {
                out.push(name);
            }
        }
    }
    out
}

fn scene_tags(scene: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = scene.get("tags").and_then(|t| t.as_array()) else {
        return out;
    };
    for tag in arr {
        if let Some(name) = json_string(tag, "name") {
            let value = name.trim().to_string();
            if !value.is_empty() && !out.iter().any(|t| t == &value) {
                out.push(value);
            }
        }
    }
    out
}

fn scene_thumbnail(scene: &serde_json::Value) -> Option<String> {
    json_string(scene, "poster")
        .or_else(|| json_string(scene, "image"))
        .or_else(|| json_string(scene, "poster_image"))
        .map(|s| s.to_string())
        .or_else(|| {
            scene
                .pointer("/posters/large")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
}

fn scene_id(scene: &serde_json::Value) -> Option<String> {
    json_string(scene, "id").map(|s| s.to_string()).or_else(|| {
        scene
            .get("_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|n| n as i64)))
            .map(|n| n.to_string())
    })
}

fn normalize_remote_id(kind: &str, id: &str) -> String {
    let trimmed = id.trim().trim_start_matches('/');
    if trimmed.starts_with("scenes/") || trimmed.starts_with("jav/") {
        return trimmed.to_string();
    }
    format!("{}/{}", kind, trimmed)
}

fn remote_id_token_regex() -> &'static Regex {
    #[allow(non_upper_case_globals)]
    static re: OnceLock<Regex> = OnceLock::new();
    re.get_or_init(|| Regex::new(remote_id_safe).expect("remote id regex"))
}

/// Validate ThePornDB remote id for URL path use (kind + opaque id only).
pub fn validate_remote_id(remote_id: &str) -> Result<(String, String), SourceFailure> {
    let trimmed = remote_id.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB remote id rejected",
            false,
        ));
    }
    let (kind, id) = match trimmed.split_once('/') {
        Some((kind, id)) => (kind, id),
        None => ("scenes", trimmed),
    };
    if !matches!(kind, "scenes" | "jav") {
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB remote id kind must be scenes or jav",
            false,
        ));
    }
    if id.is_empty() || id.contains('/') || !remote_id_token_regex().is_match(id) {
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB remote id contains invalid characters",
            false,
        ));
    }
    Ok((kind.to_string(), id.to_string()))
}

pub fn scene_value_to_candidate(scene: &serde_json::Value, kind: &str) -> Option<ScrapeCandidate> {
    let id = scene_id(scene)?;
    let source_id = normalize_remote_id(kind, &id);
    Some(ScrapeCandidate {
        source_id,
        title: json_string(scene, "title").map(|s| s.to_string()),
        date: json_string(scene, "date").map(|s| s.to_string()),
        studio: scene_studio(scene),
        performers: scene_performers(scene),
        thumbnail_url: scene_thumbnail(scene),
        kind: kind.to_string(),
        summary: json_string(scene, "description").map(|s| s.to_string()),
        tags: scene_tags(scene),
    })
}

pub fn scene_value_to_scraped(scene: &serde_json::Value, kind: &str) -> Option<ScrapedMetadata> {
    let candidate = scene_value_to_candidate(scene, kind)?;
    Some(candidate_to_scraped(&candidate))
}

/// What the user picked. It comes back from the page, so its id is checked again
pub fn picked_to_scraped(mut candidate: ScrapeCandidate) -> Result<ScrapedMetadata, SourceFailure> {
    if candidate.kind != stashdb_kind {
        let (kind, id) = validate_remote_id(&candidate.source_id)?;
        candidate.source_id = format!("{kind}/{id}");
        candidate.kind = kind;
    } else if !remote_id_token_regex().is_match(&candidate.source_id) {
        let message = "StashDB scene id contains invalid characters";
        return Err(SourceFailure::new(stashdb_kind, message, false));
    }
    Ok(candidate_to_scraped(&candidate))
}

pub fn candidate_to_scraped(candidate: &ScrapeCandidate) -> ScrapedMetadata {
    let source = if candidate.kind == stashdb_kind { stashdb_kind } else { source_key };
    ScrapedMetadata {
        title: candidate.title.clone(),
        studio: candidate.studio.clone(),
        release_date: candidate.date.clone(),
        summary: candidate.summary.clone(),
        cover_image: candidate.thumbnail_url.clone(),
        tags: candidate.tags.clone(),
        actors: candidate.performers.clone(),
        remote_id: Some(candidate.source_id.clone()),
        source_key: Some(source.to_string()),
    }
}

fn parse_data_array(body: &str) -> Result<Vec<serde_json::Value>, SourceFailure> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        SourceFailure::new(
            source_key,
            format!("Failed to parse ThePornDB JSON: {e}"),
            true,
        )
    })?;
    if let Some(arr) = json.get("data").and_then(|d| d.as_array()) {
        return Ok(arr.clone());
    }
    if let Some(obj) = json.get("data").filter(|d| d.is_object()) {
        return Ok(vec![obj.clone()]);
    }
    // Some hash endpoints may return the scene object at the root
    if json.get("id").is_some() || json.get("title").is_some() {
        return Ok(vec![json]);
    }
    Ok(Vec::new())
}

fn parse_data_object(body: &str) -> Result<Option<serde_json::Value>, SourceFailure> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        SourceFailure::new(
            source_key,
            format!("Failed to parse ThePornDB JSON: {e}"),
            true,
        )
    })?;
    if let Some(obj) = json.get("data").filter(|d| d.is_object()) {
        return Ok(Some(obj.clone()));
    }
    if json.get("id").is_some() {
        return Ok(Some(json));
    }
    Ok(None)
}

/// `doubtful` leaves even a single scene to the user
fn outcome_from_scenes(
    scenes: &[serde_json::Value],
    kind: &str,
    doubtful: bool,
) -> Result<ThePornDbOutcome, SourceFailure> {
    let mut candidates = Vec::new();
    for scene in scenes {
        if let Some(c) = scene_value_to_candidate(scene, kind) {
            candidates.push(c);
        }
    }
    match candidates.len() {
        0 => Err(soft_miss_failure(
            SoftMissKind::EmptyResult,
            format!("ThePornDB {kind} search returned no usable scenes"),
        )),
        1 if !doubtful => Ok(ThePornDbOutcome::Auto(candidate_to_scraped(&candidates[0]))),
        _ => Ok(ThePornDbOutcome::Candidates(candidates)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SoftMissKind {
    NotFound,
    EmptyResult,
    SkippedEmpty,
}

fn soft_miss_failure(kind: SoftMissKind, message: impl Into<String>) -> SourceFailure {
    let mut err = SourceFailure::new(source_key, message, false);
    if matches!(kind, SoftMissKind::NotFound) {
        err.http_status = Some(404);
    }
    err
}

fn is_soft_miss(err: &SourceFailure) -> bool {
    if err.retryable_degrade {
        return false;
    }
    match err.http_status {
        Some(404) => true,
        Some(_) => false,
        None => {
            let m = err.message.as_str();
            m.ends_with("search returned no usable scenes")
                || m == "ThePornDB id lookup missing data"
                || m == "ThePornDB id lookup missing scene id"
                || m == "ThePornDB parse skipped: empty query"
                || m == "ThePornDB hash skipped: empty phash"
        }
    }
}

fn is_hard_degrade(err: &SourceFailure) -> bool {
    matches!(err.http_status, Some(401) | Some(403) | Some(429))
        || (err.retryable_degrade
            && err
                .http_status
                .map(|s| (500..600).contains(&s))
                .unwrap_or(false))
        || (err.retryable_degrade && err.http_status.is_none())
}

async fn fetch_by_remote_id(
    settings: &AppSettings,
    probe: &JsonGetProbe,
    remote_id: &str,
) -> Result<ThePornDbOutcome, SourceFailure> {
    let (kind, id) = validate_remote_id(remote_id)?;
    let url = format!("{}/{}/{}", base_url(settings), kind, urlencoding_path(&id));
    let (status, text) = get_json(settings, probe, url).await?;
    if status == 404 {
        return Err(soft_miss_failure(
            SoftMissKind::NotFound,
            "ThePornDB id lookup returned 404",
        ));
    }
    let scene = parse_data_object(&text)?.ok_or_else(|| {
        soft_miss_failure(
            SoftMissKind::EmptyResult,
            "ThePornDB id lookup missing data",
        )
    })?;
    let scraped = scene_value_to_scraped(&scene, &kind).ok_or_else(|| {
        soft_miss_failure(
            SoftMissKind::EmptyResult,
            "ThePornDB id lookup missing scene id",
        )
    })?;
    Ok(ThePornDbOutcome::Auto(scraped))
}

async fn fetch_by_hash(
    settings: &AppSettings,
    probe: &JsonGetProbe,
    kind: &str,
    phash: &str,
) -> Result<ThePornDbOutcome, SourceFailure> {
    let hash = phash.trim();
    if hash.is_empty() {
        return Err(soft_miss_failure(
            SoftMissKind::SkippedEmpty,
            "ThePornDB hash skipped: empty phash",
        ));
    }
    let url = format!(
        "{}/{}/hash/{}?type=PHASH",
        base_url(settings),
        kind,
        urlencoding_path(hash)
    );
    let (status, text) = get_json(settings, probe, url).await?;
    if status == 404 {
        return Err(soft_miss_failure(
            SoftMissKind::NotFound,
            format!("ThePornDB {kind} hash not found"),
        ));
    }
    let scenes = parse_data_array(&text)?;
    outcome_from_scenes(&scenes, kind, false)
}

/// Whether the work names a number and it is not the file's
fn has_other_number(scene: &serde_json::Value, number: &str, settings: &AppSettings) -> bool {
    let finder = NumberFinder::new(&settings.number_rules);
    let named: Vec<String> = ["sku", "title"]
        .into_iter()
        .filter_map(|key| finder.find(json_string(scene, key)?))
        .map(|found| found.number)
        .collect();
    !named.is_empty() && !named.iter().any(|other| same_number(number, other))
}

/// `300MIUM-123` is also listed as `MIUM-123`
fn same_number(a: &str, b: &str) -> bool {
    let (a, b) = (number_key(a), number_key(b));
    let short = |key: &str| {
        let maker = key.trim_start_matches(|c: char| c.is_ascii_digit());
        (key.len() - maker.len() == 3).then(|| maker.to_string())
    };
    a == b || short(&a).as_ref() == Some(&b) || short(&b).as_ref() == Some(&a)
}

/// `number` is the one in the file name: a single hit with another one is not applied
async fn fetch_by_parse(
    settings: &AppSettings,
    probe: &JsonGetProbe,
    kind: &str,
    parse: &str,
    number: Option<&str>,
) -> Result<ThePornDbOutcome, SourceFailure> {
    let q = parse.trim();
    if q.is_empty() {
        return Err(soft_miss_failure(
            SoftMissKind::SkippedEmpty,
            "ThePornDB parse skipped: empty query",
        ));
    }
    let url = format!(
        "{}/{}?parse={}&q={}",
        base_url(settings),
        kind,
        urlencoding_query(q),
        urlencoding_query(q)
    );
    let (status, text) = get_json(settings, probe, url).await?;
    if status == 404 {
        return Err(soft_miss_failure(
            SoftMissKind::NotFound,
            format!("ThePornDB {kind} parse not found"),
        ));
    }
    let scenes = parse_data_array(&text)?;
    let doubtful = number.is_some_and(|number| {
        scenes.iter().any(|s| scene_id(s).is_some() && has_other_number(s, number, settings))
    });
    outcome_from_scenes(&scenes, kind, doubtful)
}

fn urlencoding_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

fn urlencoding_path(value: &str) -> String {
    // Hash values are hex; keep conservative encoding
    urlencoding_query(value).replace('+', "%20")
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn other_kind(kind: &str) -> &'static str {
    if kind == "jav" {
        "scenes"
    } else {
        "jav"
    }
}

/// Query ThePornDB: known id → phash → filename parse/q. JAV uses /jav.
pub async fn scrape_with_theporndb(
    file_path: &Path,
    phash: Option<&str>,
    settings: &AppSettings,
    probe: &JsonGetProbe,
    known_remote_id: Option<&str>,
) -> Result<ThePornDbOutcome, SourceFailure> {
    if !settings.theporndb_source.enabled {
        return Err(SourceFailure::new(
            source_key,
            "ThePornDB source disabled",
            false,
        ));
    }
    // Force token check early (also redacts later errors).
    let _ = bearer_headers(settings)?;

    if let Some(id) = known_remote_id.map(str::trim).filter(|s| !s.is_empty()) {
        match fetch_by_remote_id(settings, probe, id).await {
            Ok(outcome) => return Ok(outcome),
            Err(e) if e.http_status == Some(429) || e.retryable_degrade => return Err(e),
            Err(e) => {
                eprintln!(
                    "ThePornDB id lookup failed, falling back: {}",
                    redact_msg(settings, &e.message)
                );
            }
        }
    }

    let stem = file_stem(file_path);
    let number = crate::number_rules::extract_number(&stem, &settings.number_rules);
    let primary_kind = if number.is_some() { "jav" } else { "scenes" };

    if let Some(hash) = phash.map(str::trim).filter(|s| !s.is_empty()) {
        match fetch_by_hash(settings, probe, primary_kind, hash).await {
            Ok(outcome) => return Ok(outcome),
            Err(e) if is_hard_degrade(&e) => return Err(e),
            Err(e) if is_soft_miss(&e) => {
                eprintln!(
                    "ThePornDB {} hash soft-miss: {}",
                    primary_kind,
                    redact_msg(settings, &e.message)
                );
                // Misclassified JAV (or scenes) should retry the other kind once
                let alt = other_kind(primary_kind);
                match fetch_by_hash(settings, probe, alt, hash).await {
                    Ok(outcome) => return Ok(outcome),
                    Err(e2) if is_hard_degrade(&e2) => return Err(e2),
                    Err(e2) => {
                        eprintln!(
                            "ThePornDB {} hash soft-miss/fail: {}",
                            alt,
                            redact_msg(settings, &e2.message)
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "ThePornDB {} hash fail: {}",
                    primary_kind,
                    redact_msg(settings, &e.message)
                );
            }
        }
    }

    // Primary kind may use extracted JAV code; alternate kind uses the original stem
    let number = number.as_deref();
    let parse_query = number.unwrap_or(&stem);
    match fetch_by_parse(
        settings,
        probe,
        primary_kind,
        parse_query,
        number,
    )
    .await
    {
        Ok(outcome) => Ok(outcome),
        Err(e) if is_hard_degrade(&e) => Err(e),
        Err(e) if is_soft_miss(&e) => {
            // Filenames like "Take-12" may look like JAV; retry the other kind with stem
            let alt = other_kind(primary_kind);
            match fetch_by_parse(settings, probe, alt, &stem, number).await {
                Ok(outcome) => Ok(outcome),
                Err(e2) if is_hard_degrade(&e2) => Err(e2),
                Err(e2) => Err(SourceFailure::new(
                    source_key,
                    redact_msg(settings, &e2.message),
                    e2.retryable_degrade,
                )
                .with_status_opt(e2.http_status)),
            }
        }
        Err(e) => Err(SourceFailure::new(
            source_key,
            redact_msg(settings, &e.message),
            e.retryable_degrade,
        )
        .with_status_opt(e.http_status)),
    }
}

trait WithStatusOpt {
    fn with_status_opt(self, status: Option<u16>) -> Self;
}

impl WithStatusOpt for SourceFailure {
    fn with_status_opt(mut self, status: Option<u16>) -> Self {
        if let Some(code) = status {
            self.http_status = Some(code);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scraper::SourceFailure;
    use std::sync::{Arc, Mutex};

    fn sample_scene(id: &str, title: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "title": title,
            "description": "Plot",
            "date": "2024-01-02",
            "poster": "https://img.test/p.jpg",
            "site": { "name": "Demo Site" },
            "performers": [{ "name": "Ada" }, { "name": "Bea" }],
            "tags": [{ "name": "Outdoor" }]
        })
    }

    #[test]
    fn parse_scenes_and_jav_search_bodies() {
        let body = serde_json::json!({
            "data": [sample_scene("aaa", "Scene A")]
        })
        .to_string();
        let scenes = parse_data_array(&body).unwrap();
        let outcome = outcome_from_scenes(&scenes, "scenes", false).unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.remote_id.as_deref(), Some("scenes/aaa"));
                assert_eq!(meta.title.as_deref(), Some("Scene A"));
                assert_eq!(meta.studio.as_deref(), Some("Demo Site"));
                assert_eq!(meta.actors, vec!["Ada".to_string(), "Bea".to_string()]);
                assert_eq!(meta.cover_image.as_deref(), Some("https://img.test/p.jpg"));
            }
            ThePornDbOutcome::Candidates(_) => panic!("expected auto"),
        }

        let jav_body = serde_json::json!({
            "data": [sample_scene("j1", "SSNI-644 Title")]
        })
        .to_string();
        let scenes = parse_data_array(&jav_body).unwrap();
        let outcome = outcome_from_scenes(&scenes, "jav", false).unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.remote_id.as_deref(), Some("jav/j1"));
            }
            _ => panic!("expected auto"),
        }
    }

    #[test]
    fn multiple_results_return_candidates() {
        let body = serde_json::json!({
            "data": [
                sample_scene("a", "One"),
                sample_scene("b", "Two")
            ]
        })
        .to_string();
        let scenes = parse_data_array(&body).unwrap();
        match outcome_from_scenes(&scenes, "scenes", false).unwrap() {
            ThePornDbOutcome::Candidates(list) => {
                assert_eq!(list.len(), 2);
                assert_eq!(list[0].source_id, "scenes/a");
                assert_eq!(list[1].title.as_deref(), Some("Two"));
            }
            _ => panic!("expected candidates"),
        }
    }

    #[test]
    fn token_never_appears_in_transport_error() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let probe: JsonGetProbe = Box::new(move |_url, _headers| {
            Box::pin(
                async move { Err("upstream rejected Bearer tpdb-secret-token-xyz".to_string()) },
            )
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tpdb-secret-token-xyz".to_string();
        let err = rt
            .block_on(scrape_with_theporndb(
                Path::new("/tmp/SSNI-644.mp4"),
                None,
                &settings,
                &probe,
                None,
            ))
            .unwrap_err();
        assert!(!err.message.contains("tpdb-secret-token-xyz"));
        assert!(err.message.contains("[REDACTED]"));
    }

    #[test]
    fn insecure_remote_http_still_redacts_token_on_request() {
        use crate::settings::{
            theporndb_insecure_url_warning, theporndb_url_insecure_scheme_warning,
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let probe: JsonGetProbe = Box::new(move |_url, _headers| {
            Box::pin(
                async move { Err("upstream rejected Bearer tpdb-secret-token-xyz".to_string()) },
            )
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_url = "http://api.theporndb.net".to_string();
        settings.theporndb_api_token = "tpdb-secret-token-xyz".to_string();
        assert_eq!(
            theporndb_url_insecure_scheme_warning(&settings.theporndb_url),
            Some(theporndb_insecure_url_warning)
        );
        let err = rt
            .block_on(scrape_with_theporndb(
                Path::new("/tmp/SSNI-644.mp4"),
                None,
                &settings,
                &probe,
                None,
            ))
            .unwrap_err();
        assert!(!err.message.contains("tpdb-secret-token-xyz"));
        assert!(err.message.contains("[REDACTED]"));
    }

    #[test]
    fn loopback_http_url_is_not_flagged_insecure() {
        use crate::settings::theporndb_url_insecure_scheme_warning;
        let mut settings = AppSettings::default();
        settings.theporndb_url = "http://localhost:18080".to_string();
        assert!(theporndb_url_insecure_scheme_warning(&settings.theporndb_url).is_none());
        settings.theporndb_url = "http://[::1]/".to_string();
        assert!(theporndb_url_insecure_scheme_warning(&settings.theporndb_url).is_none());
    }

    #[test]
    fn auth_401_and_403_degrade() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for code in [401u16, 403u16] {
            let probe: JsonGetProbe = Box::new(move |_url, _headers| {
                Box::pin(async move { Ok((code, "nope".to_string(), None)) })
            });
            let mut settings = AppSettings::default();
            settings.theporndb_source.enabled = true;
            settings.theporndb_api_token = "tok".to_string();
            let err = rt
                .block_on(scrape_with_theporndb(
                    Path::new("/tmp/x.mp4"),
                    Some("abc"),
                    &settings,
                    &probe,
                    None,
                ))
                .unwrap_err();
            assert_eq!(err.http_status, Some(code));
            assert!(err.retryable_degrade);
            assert!(!err.message.contains("tok"));
        }
    }

    #[test]
    fn http_429_respects_retry_after_then_degrades() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let calls = Arc::new(Mutex::new(0u32));
        let calls_c = Arc::clone(&calls);
        let probe: JsonGetProbe = Box::new(move |_url, _headers| {
            let calls = Arc::clone(&calls_c);
            Box::pin(async move {
                *calls.lock().unwrap() += 1;
                Ok((429u16, "slow down".to_string(), Some(0u64)))
            })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        // Other tests must not wait for this refusal
        settings.theporndb_url = "https://refuses.test".to_string();
        let err = rt
            .block_on(scrape_with_theporndb(
                Path::new("/tmp/x.mp4"),
                Some("ph"),
                &settings,
                &probe,
                None,
            ))
            .unwrap_err();
        assert_eq!(err.http_status, Some(429));
        assert!(err.retryable_degrade);
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[test]
    fn timeout_like_transport_degrades() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let probe: JsonGetProbe = Box::new(move |_url, _headers| {
            Box::pin(async move { Err("request timeout after 20s".to_string()) })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        let err = rt
            .block_on(scrape_with_theporndb(
                Path::new("/tmp/x.mp4"),
                None,
                &settings,
                &probe,
                None,
            ))
            .unwrap_err();
        assert!(err.retryable_degrade);
        assert!(err.message.contains("timeout") || err.message.contains("transport"));
    }

    #[test]
    fn known_id_and_phash_paths_hit_expected_urls() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let urls_c = Arc::clone(&urls);
        let body = serde_json::json!({ "data": sample_scene("sid", "ByHash") }).to_string();
        let probe: JsonGetProbe = Box::new(move |url, _headers| {
            let urls = Arc::clone(&urls_c);
            let body = body.clone();
            Box::pin(async move {
                urls.lock().unwrap().push(url.clone());
                if url.contains("/hash/") {
                    Ok((200u16, body, None))
                } else {
                    Ok((404u16, r#"{"message":"Not Found"}"#.to_string(), None))
                }
            })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        let outcome = rt
            .block_on(scrape_with_theporndb(
                Path::new("/tmp/x.mp4"),
                Some("deadbeef"),
                &settings,
                &probe,
                Some("scenes/sid"),
            ))
            .unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.title.as_deref(), Some("ByHash"));
            }
            _ => panic!("expected auto"),
        }
        let captured = urls.lock().unwrap();
        assert!(captured[0].contains("/scenes/sid"));
        assert!(!captured[0].contains("tok"));
        assert!(captured.iter().any(|u| u.contains("/scenes/hash/deadbeef")));
        assert!(captured.iter().any(|u| u.contains("type=PHASH")));
    }

    #[test]
    fn reject_path_traversal_remote_id() {
        let err = validate_remote_id("../etc/passwd").unwrap_err();
        assert!(err.message.contains("rejected") || err.message.contains("invalid"));
        let err = validate_remote_id("scenes/abc?x=1").unwrap_err();
        assert!(err.message.contains("rejected") || err.message.contains("invalid"));
        let err = validate_remote_id("movies/abc").unwrap_err();
        assert!(err.message.contains("kind"));
        let ok = validate_remote_id("jav/SSNI-644").unwrap();
        assert_eq!(ok, ("jav".to_string(), "SSNI-644".to_string()));
    }

    #[test]
    fn parse_miss_on_jav_like_name_retries_scenes() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let urls_c = Arc::clone(&urls);
        let scene_body =
            serde_json::json!({ "data": [sample_scene("s1", "Part Twelve")] }).to_string();
        let probe: JsonGetProbe = Box::new(move |url, _headers| {
            let urls = Arc::clone(&urls_c);
            let scene_body = scene_body.clone();
            Box::pin(async move {
                urls.lock().unwrap().push(url.clone());
                if url.contains("/jav?") {
                    Ok((404u16, r#"{"message":"Not Found"}"#.to_string(), None))
                } else {
                    Ok((200u16, scene_body, None))
                }
            })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        let outcome = rt
            .block_on(scrape_with_theporndb(
                Path::new("/library/Take-12.mp4"),
                None,
                &settings,
                &probe,
                None,
            ))
            .unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.remote_id.as_deref(), Some("scenes/s1"));
            }
            _ => panic!("expected auto via scenes fallback"),
        }
        let captured = urls.lock().unwrap();
        assert!(captured
            .iter()
            .any(|u| u.contains("/jav?") && u.contains("parse=TAKE-12")));
        let scenes = captured
            .iter()
            .find(|u| u.contains("/scenes?"))
            .expect("expected /scenes fallback");
        assert!(
            scenes.contains("parse=Take-12") && scenes.contains("q=Take-12"),
            "scenes fallback must use original stem, got {scenes}"
        );
        assert!(
            !scenes.contains("TAKE-12"),
            "scenes fallback must not reuse extracted JAV code"
        );
    }

    #[test]
    fn a_picked_scene_is_stored_under_its_own_source() {
        let pick = |kind: &str, id: &str| {
            let mut candidate = scene_value_to_candidate(&sample_scene("a", "T"), "scenes").unwrap();
            (candidate.kind, candidate.source_id) = (kind.into(), id.into());
            let scraped = picked_to_scraped(candidate).ok()?;
            Some((scraped.source_key?, scraped.remote_id?))
        };
        let stored = |source: &str, id: &str| Some((source.to_string(), id.to_string()));
        assert_eq!(pick("stashdb", "1f-2e"), stored("stashdb", "1f-2e"));
        assert_eq!(pick("scenes", "jav/x"), stored("theporndb", "jav/x"));
        assert_eq!(pick("stashdb", "../x"), None);
        assert_eq!(pick("scenes", "../x"), None);
    }

    #[test]
    fn a_single_hit_with_another_number_is_the_users_choice() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        for (file, sku, title, auto) in [
            ("ABC-123", Some("ABC-1234"), "Look-alike", false),
            ("ABC-123", None, "ABC-1234 Look-alike", false),
            ("ABC-123", Some("abc123"), "Same", true),
            ("300MIUM-123", Some("MIUM-123"), "Same", true),
            ("MIUM-123", None, "300MIUM-123 Same", true),
            ("ABC-123", None, "No number", true),
            ("Beach Day", Some("ABC-1234"), "File without number", true),
        ] {
            let mut scene = sample_scene("one", title);
            scene["sku"] = serde_json::json!(sku);
            let body = serde_json::json!({ "data": [scene] }).to_string();
            let probe: JsonGetProbe = Box::new(move |_, _| {
                let body = body.clone();
                Box::pin(async move { Ok((200, body, None)) })
            });
            let path = format!("/library/{file}.mp4");
            let run = scrape_with_theporndb(Path::new(&path), None, &settings, &probe, None);
            match rt.block_on(run).unwrap() {
                ThePornDbOutcome::Auto(_) => assert!(auto, "{file} took {sku:?} {title}"),
                ThePornDbOutcome::Candidates(found) => {
                    assert!(!auto, "{file} refused {sku:?} {title}");
                    assert_eq!(found.len(), 1);
                }
            }
        }
    }

    #[test]
    fn hash_miss_on_jav_retries_scenes_hash() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let urls_c = Arc::clone(&urls);
        let scene_body =
            serde_json::json!({ "data": [sample_scene("s-hash", "ByScenesHash")] }).to_string();
        let probe: JsonGetProbe = Box::new(move |url, _headers| {
            let urls = Arc::clone(&urls_c);
            let scene_body = scene_body.clone();
            Box::pin(async move {
                urls.lock().unwrap().push(url.clone());
                if url.contains("/jav/hash/") {
                    Ok((404u16, r#"{"message":"Not Found"}"#.to_string(), None))
                } else if url.contains("/scenes/hash/") {
                    Ok((200u16, scene_body, None))
                } else {
                    Ok((404u16, r#"{"message":"Not Found"}"#.to_string(), None))
                }
            })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        settings.theporndb_source.request_interval_ms = 0;
        let outcome = rt
            .block_on(scrape_with_theporndb(
                Path::new("/library/Take-12.mp4"),
                Some("deadbeef"),
                &settings,
                &probe,
                None,
            ))
            .unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.remote_id.as_deref(), Some("scenes/s-hash"));
            }
            _ => panic!("expected auto via scenes hash fallback"),
        }
        let captured = urls.lock().unwrap();
        assert!(captured
            .iter()
            .any(|u| u.contains("/jav/hash/deadbeef") && u.contains("type=PHASH")));
        assert!(captured
            .iter()
            .any(|u| u.contains("/scenes/hash/deadbeef") && u.contains("type=PHASH")));
    }

    #[test]
    fn jav_filename_uses_jav_parse_endpoint() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let urls_c = Arc::clone(&urls);
        let body = serde_json::json!({ "data": [sample_scene("j9", "JAV")] }).to_string();
        let probe: JsonGetProbe = Box::new(move |url, headers| {
            let urls = Arc::clone(&urls_c);
            let body = body.clone();
            Box::pin(async move {
                assert!(headers
                    .iter()
                    .any(|(k, v)| k == "Authorization" && v == "Bearer tok"));
                urls.lock().unwrap().push(url);
                Ok((200u16, body, None))
            })
        });
        let mut settings = AppSettings::default();
        settings.theporndb_source.enabled = true;
        settings.theporndb_api_token = "tok".to_string();
        let outcome = rt
            .block_on(scrape_with_theporndb(
                Path::new("/library/SSNI-644.mp4"),
                None,
                &settings,
                &probe,
                None,
            ))
            .unwrap();
        match outcome {
            ThePornDbOutcome::Auto(meta) => {
                assert_eq!(meta.remote_id.as_deref(), Some("jav/j9"));
            }
            _ => panic!("expected auto"),
        }
        let url = &urls.lock().unwrap()[0];
        assert!(url.contains("/jav?"));
        assert!(url.contains("parse=SSNI-644"));
    }

    #[test]
    fn source_failure_helper_smoke() {
        let f = SourceFailure::new(source_key, "x", true).with_status(503);
        assert_eq!(f.http_status, Some(503));
    }
}
