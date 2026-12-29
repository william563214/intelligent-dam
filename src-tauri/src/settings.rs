use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[allow(non_upper_case_globals)]
pub(crate) const settings_filename: &str = "settings.json";

#[allow(non_upper_case_globals)]
const settings_temp_extension: &str = "json.tmp";

#[allow(non_upper_case_globals)]
const settings_backup_extension: &str = "json.bak";

#[allow(non_upper_case_globals)]
const settings_unreadable_extension: &str = "json.unreadable";

#[allow(non_upper_case_globals)]
const default_stashdb_graphql_url: &str = "https://stashdb.org/graphql";

#[allow(non_upper_case_globals)]
const legacy_stashdb_base_url: &str = "https://stashdb.org";

#[allow(non_upper_case_globals)]
const default_theporndb_url_value: &str = "https://api.theporndb.net";

/// User-facing / ErrorLog warn when theporndb_url is non-https outside loopback (#122)
#[allow(non_upper_case_globals)]
pub const theporndb_insecure_url_warning: &str =
    "ThePornDB URL 未使用 https，Bearer token 可能以明文傳送";

/// ErrorLog category for settings-time theporndb URL scheme warns (#122)
#[allow(non_upper_case_globals)]
pub const theporndb_url_warning_category: &str = "settings";

#[allow(non_upper_case_globals)]
const default_request_interval_ms_value: u64 = 1000;

#[allow(non_upper_case_globals)]
const max_request_interval_ms: u64 = 60_000;

fn default_stashdb_url() -> String {
    default_stashdb_graphql_url.to_string()
}

fn default_theporndb_url() -> String {
    default_theporndb_url_value.to_string()
}

fn default_output_template() -> String {
    // Relative templates resolve against organize_output_root when set
    // otherwise the source file parent Prefer an absolute organize root so
    // the same studio lands in one folder Moves under a recursive watch tree
    // are suppressed + skip-already-organized so loops are safe
    "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string()
}

fn default_near_phash_max_distance_setting() -> u32 {
    crate::phash::default_near_phash_max_distance
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

#[allow(non_upper_case_globals)]
const default_queue_concurrency_value: u32 = 2;

#[allow(non_upper_case_globals)]
const min_queue_concurrency: u32 = 1;

#[allow(non_upper_case_globals)]
const max_queue_concurrency: u32 = 16;

#[allow(non_upper_case_globals)]
const default_queue_max_attempts_value: u32 = 3;

#[allow(non_upper_case_globals)]
const min_queue_max_attempts: u32 = 1;

#[allow(non_upper_case_globals)]
const max_queue_max_attempts: u32 = 10;

#[allow(non_upper_case_globals)]
pub const env_queue_concurrency: &str = "IDAM_QUEUE_CONCURRENCY";

#[allow(non_upper_case_globals)]
pub const env_queue_max_attempts: &str = "IDAM_QUEUE_MAX_ATTEMPTS";

fn default_queue_concurrency() -> u32 {
    default_queue_concurrency_value
}

fn default_queue_max_attempts() -> u32 {
    default_queue_max_attempts_value
}

#[allow(non_upper_case_globals)]
const default_backup_retention_count_value: u32 = 10;

fn default_backup_retention_count() -> u32 {
    default_backup_retention_count_value
}

fn default_backup_schedule() -> BackupSchedule {
    BackupSchedule::Off
}

fn default_library_view() -> LibraryViewMode {
    LibraryViewMode::Grid
}

#[allow(non_upper_case_globals)]
const default_page_size_value: u32 = 40;

#[allow(non_upper_case_globals)]
const min_page_size_value: u32 = 10;

#[allow(non_upper_case_globals)]
const max_page_size_value: u32 = 200;

fn default_page_size() -> u32 {
    default_page_size_value
}

fn default_log_level() -> LogLevel {
    LogLevel::Info
}

fn default_log_to_file() -> bool {
    false
}

#[allow(non_upper_case_globals)]
const default_min_free_disk_mb_value: u64 = 500;

#[allow(non_upper_case_globals)]
const max_min_free_disk_mb: u64 = 1_048_576;

fn default_min_free_disk_mb() -> u64 {
    default_min_free_disk_mb_value
}

fn default_thumbnail_density() -> ThumbnailDensity {
    ThumbnailDensity::Medium
}

fn default_request_interval_ms() -> u64 {
    default_request_interval_ms_value
}

fn default_avdc_priority() -> u32 {
    1
}

fn default_stashdb_priority() -> u32 {
    2
}

fn default_theporndb_priority() -> u32 {
    3
}

fn default_avdc_source() -> ScraperSourceSettings {
    ScraperSourceSettings {
        enabled: true,
        priority: default_avdc_priority(),
        request_interval_ms: default_request_interval_ms_value,
    }
}

fn default_stashdb_source() -> ScraperSourceSettings {
    ScraperSourceSettings {
        enabled: true,
        priority: default_stashdb_priority(),
        request_interval_ms: default_request_interval_ms_value,
    }
}

fn default_theporndb_source() -> ScraperSourceSettings {
    ScraperSourceSettings {
        enabled: false,
        priority: default_theporndb_priority(),
        request_interval_ms: default_request_interval_ms_value,
    }
}

/// Clamp persisted near-phash threshold to a sane Hamming range.
pub fn clamp_near_phash_max_distance(value: u32) -> u32 {
    crate::phash::clamp_near_phash_max_distance(value)
}

/// Clamp request interval to avoid runaway sleeps.
pub fn clamp_request_interval_ms(value: u64) -> u64 {
    value.min(max_request_interval_ms)
}

/// Redact secret-looking substrings so keys never land in ErrorLog / logs.
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            continue;
        }
        if out.contains(trimmed) {
            out = out.replace(trimmed, "[REDACTED]");
        }
    }
    out
}

/// Mask Bearer / ApiKey header values that may appear in transport errors.
pub fn redact_auth_header_values(text: &str) -> String {
    let mut out = text.to_string();
    // Bearer tokens
    if let Ok(re) = regex::Regex::new(r"(?i)(Bearer)\s+\S+") {
        out = re.replace_all(&out, "$1 [REDACTED]").into_owned();
    }
    // ApiKey header style (ApiKey: value / ApiKey=value)
    if let Ok(re) = regex::Regex::new(r"(?i)(ApiKey)\s*[:=]\s*\S+") {
        out = re.replace_all(&out, "$1 [REDACTED]").into_owned();
    }
    // Authorization: <scheme> <token>
    if let Ok(re) = regex::Regex::new(r"(?i)(Authorization)\s*[:=]\s*\S+(?:\s+\S+)?") {
        out = re.replace_all(&out, "$1 [REDACTED]").into_owned();
    }
    out
}

/// Full sanitizer for ErrorLog / UI error strings (#97).
pub fn sanitize_error_message(text: &str, secrets: &[&str]) -> String {
    redact_auth_header_values(&redact_secrets(text, secrets))
}

/// Collect configured API secrets for log redaction.
pub fn settings_secrets(settings: &AppSettings) -> Vec<&str> {
    let mut secrets = Vec::new();
    if !settings.stashdb_api_key.trim().is_empty() {
        secrets.push(settings.stashdb_api_key.as_str());
    }
    if !settings.theporndb_api_token.trim().is_empty() {
        secrets.push(settings.theporndb_api_token.as_str());
    }
    secrets
}

/// True for localhost / 127.0.0.1 / ::1 hosts used in local testing (#122)
pub fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return false;
    };
    let host = host.trim_matches(|c| c == '[' || c == ']');
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// Warn when theporndb_url scheme is not https outside loopback (#122)
///
/// Never include API keys or Bearer tokens in the returned message
pub fn theporndb_url_insecure_scheme_warning(url: &str) -> Option<&'static str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    match reqwest::Url::parse(trimmed) {
        Ok(parsed) => {
            if parsed.scheme().eq_ignore_ascii_case("https") {
                return None;
            }
            if is_loopback_host(parsed.host_str()) {
                return None;
            }
            Some(theporndb_insecure_url_warning)
        }
        Err(_) => {
            // Unparseable values are not treated as remote http endpoints here
            None
        }
    }
}

/// Emit app_log warn when theporndb_url is insecure (#122)
pub fn warn_theporndb_insecure_url_if_needed(url: &str) {
    if let Some(msg) = theporndb_url_insecure_scheme_warning(url) {
        crate::app_log::warn(msg);
    }
}

/// Strip secrets for frontend SettingsResponse (#97).
/// Returns (public_settings, has_stashdb_api_key, has_theporndb_api_token).
pub fn public_settings_snapshot(settings: &AppSettings) -> (AppSettings, bool, bool) {
    let has_stashdb_api_key = !settings.stashdb_api_key.trim().is_empty();
    let has_theporndb_api_token = !settings.theporndb_api_token.trim().is_empty();
    let mut public = settings.clone();
    public.stashdb_api_key.clear();
    public.theporndb_api_token.clear();
    (public, has_stashdb_api_key, has_theporndb_api_token)
}

/// Merge secret fields on save: empty keeps existing; clear_* wipes (#97).
pub fn merge_secret_fields_on_save(
    incoming: &mut AppSettings,
    existing: &AppSettings,
    clear_stashdb_api_key: bool,
    clear_theporndb_api_token: bool,
) {
    if clear_stashdb_api_key {
        incoming.stashdb_api_key.clear();
    } else if incoming.stashdb_api_key.trim().is_empty() {
        incoming.stashdb_api_key = existing.stashdb_api_key.clone();
    }
    if clear_theporndb_api_token {
        incoming.theporndb_api_token.clear();
    } else if incoming.theporndb_api_token.trim().is_empty() {
        incoming.theporndb_api_token = existing.theporndb_api_token.clone();
    }
}

/// Automatic database backup schedule (#111)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackupSchedule {
    #[default]
    Off,
    OnStartup,
    Daily,
}

/// Clamp retention so cleanup never deletes everything
pub fn clamp_backup_retention_count(value: u32) -> u32 {
    value.max(1)
}

/// Clamp queue concurrency into `1..=16`
pub fn clamp_queue_concurrency(value: u32) -> u32 {
    value.clamp(min_queue_concurrency, max_queue_concurrency)
}

/// Clamp queue max attempts into `1..=10`
pub fn clamp_queue_max_attempts(value: u32) -> u32 {
    value.clamp(min_queue_max_attempts, max_queue_max_attempts)
}

/// Parse `IDAM_QUEUE_CONCURRENCY` when set and valid
pub fn parse_env_queue_concurrency() -> Option<u32> {
    parse_env_u32_clamped(
        env_queue_concurrency,
        std::env::var(env_queue_concurrency).ok().as_deref(),
        clamp_queue_concurrency,
    )
}

/// Parse `IDAM_QUEUE_MAX_ATTEMPTS` when set and valid
pub fn parse_env_queue_max_attempts() -> Option<u32> {
    parse_env_u32_clamped(
        env_queue_max_attempts,
        std::env::var(env_queue_max_attempts).ok().as_deref(),
        clamp_queue_max_attempts,
    )
}

/// Pure env parse helper for tests (no process env)
pub fn parse_env_u32_clamped(
    env_name: &str,
    raw: Option<&str>,
    clamp: fn(u32) -> u32,
) -> Option<u32> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    match trimmed.parse::<u32>() {
        Ok(v) => {
            let clamped = clamp(v);
            if clamped != v {
                eprintln!("warn: {env_name}={v} out of range; using {clamped}");
            }
            Some(clamped)
        }
        Err(_) => {
            eprintln!("warn: invalid {env_name}={trimmed:?}; ignoring env override");
            None
        }
    }
}

/// Resolve effective queue concurrency: env wins over settings over default
pub fn resolve_queue_concurrency(settings_value: Option<u32>) -> u32 {
    resolve_queue_concurrency_from(settings_value, parse_env_queue_concurrency())
}

/// Pure resolver for tests
pub fn resolve_queue_concurrency_from(
    settings_value: Option<u32>,
    env_override: Option<u32>,
) -> u32 {
    env_override
        .or_else(|| settings_value.map(clamp_queue_concurrency))
        .unwrap_or(default_queue_concurrency_value)
}

/// Resolve effective queue max attempts: env wins over settings over default
pub fn resolve_queue_max_attempts(settings_value: Option<u32>) -> u32 {
    resolve_queue_max_attempts_from(settings_value, parse_env_queue_max_attempts())
}

/// Pure resolver for tests
pub fn resolve_queue_max_attempts_from(
    settings_value: Option<u32>,
    env_override: Option<u32>,
) -> u32 {
    env_override
        .or_else(|| settings_value.map(clamp_queue_max_attempts))
        .unwrap_or(default_queue_max_attempts_value)
}

/// Normalize path for exclude matching (lowercase forward slashes)
pub fn normalize_path_for_exclude_match(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Compiled scan exclude rules (extensions + precompiled globs) (#96)
#[derive(Debug, Clone)]
pub enum CompiledScanExclude {
    Extension(String),
    Glob(glob::Pattern),
}

/// Precompile exclude patterns once per walk / watcher session
pub fn compile_scan_exclude_patterns(patterns: &[String]) -> Vec<CompiledScanExclude> {
    let mut out = Vec::new();
    for raw in patterns {
        let pattern = raw.trim();
        if pattern.is_empty() {
            continue;
        }
        let pat_norm = normalize_path_for_exclude_match(pattern);
        if !pat_norm.contains('/') && !pat_norm.contains('*') && !pat_norm.contains('?') {
            let ext = pat_norm.trim_start_matches('.').to_string();
            if !ext.is_empty() {
                out.push(CompiledScanExclude::Extension(ext));
            }
            continue;
        }
        match glob::Pattern::new(&pat_norm) {
            Ok(p) => out.push(CompiledScanExclude::Glob(p)),
            Err(e) => {
                eprintln!("warn: invalid scan exclude glob {pattern:?}: {e}");
            }
        }
    }
    out
}

/// True when `path` matches compiled exclude rules.
///
/// Glob patterns match against the path relative to `scan_root` when provided
/// so a root folder name cannot accidentally exclude the whole library.
pub fn path_matches_compiled_scan_exclude(
    path: &std::path::Path,
    scan_root: Option<&std::path::Path>,
    compiled: &[CompiledScanExclude],
) -> bool {
    if compiled.is_empty() {
        return false;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let relative = match scan_root {
        Some(root) => path
            .strip_prefix(root)
            .ok()
            .map(|p| normalize_path_for_exclude_match(&p.to_string_lossy())),
        None => None,
    };
    // Fallback for watcher / callers without a root: file name only for globs
    let relative_or_name = relative.unwrap_or_else(|| file_name.clone());

    for rule in compiled {
        match rule {
            CompiledScanExclude::Extension(ext) => {
                if !ext.is_empty() && extension == *ext {
                    return true;
                }
                if file_name.ends_with(&format!(".{ext}")) || file_name == *ext {
                    return true;
                }
            }
            CompiledScanExclude::Glob(pattern) => {
                if pattern.matches(&relative_or_name) || pattern.matches(&file_name) {
                    return true;
                }
            }
        }
    }
    false
}

/// Convenience wrapper that compiles patterns then matches (tests / watcher)
pub fn path_matches_scan_exclude(path: &std::path::Path, patterns: &[String]) -> bool {
    let compiled = compile_scan_exclude_patterns(patterns);
    path_matches_compiled_scan_exclude(path, None, &compiled)
}

/// Match with an explicit scan root (preferred for directory walks)
pub fn path_matches_scan_exclude_under_root(
    path: &std::path::Path,
    scan_root: &std::path::Path,
    patterns: &[String],
) -> bool {
    let compiled = compile_scan_exclude_patterns(patterns);
    path_matches_compiled_scan_exclude(path, Some(scan_root), &compiled)
}

/// Library browser layout modes (#98 / #102)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LibraryViewMode {
    #[default]
    Grid,
    List,
    Wall,
}

/// Application / ErrorLog severity (#98)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

/// Clamp default page size to a sane library range (10..=200)
pub fn clamp_default_page_size(value: u32) -> u32 {
    value.clamp(min_page_size_value, max_page_size_value)
}

/// Identity clamp kept for symmetry with other settings helpers
pub fn clamp_log_level(value: LogLevel) -> LogLevel {
    value
}

/// Clamp min free disk MB: 0 disables the gate; upper bound keeps settings sane
pub fn clamp_min_free_disk_mb(value: u64) -> u64 {
    value.min(max_min_free_disk_mb)
}

/// Sprite / VTT frame density presets (#75)
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThumbnailDensity {
    Low,
    #[default]
    Medium,
    High,
}

/// Cover / sprite / VTT generation options derived from settings (#75)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaGenOptions {
    pub min_free_disk_mb: u64,
    pub thumbnail_density: ThumbnailDensity,
}

impl Default for MediaGenOptions {
    fn default() -> Self {
        Self {
            min_free_disk_mb: default_min_free_disk_mb_value,
            thumbnail_density: ThumbnailDensity::Medium,
        }
    }
}

impl From<&AppSettings> for MediaGenOptions {
    fn from(settings: &AppSettings) -> Self {
        Self {
            min_free_disk_mb: settings.min_free_disk_mb,
            thumbnail_density: settings.thumbnail_density,
        }
    }
}

impl ThumbnailDensity {
    /// Lenient parse so unknown strings become Medium without failing settings load
    pub fn parse_lenient(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Self::Low,
            "high" => Self::High,
            "medium" => Self::Medium,
            _ => Self::Medium,
        }
    }

    /// Sprite sheet grid (cols, rows) for this density
    pub fn sprite_grid(self) -> (u32, u32) {
        match self {
            Self::Low => (5, 5),
            Self::Medium => (10, 10),
            Self::High => (10, 15),
        }
    }

    /// Total sprite frames (= VTT cue count)
    #[cfg(test)]
    pub fn target_frame_count(self) -> u32 {
        let (cols, rows) = self.sprite_grid();
        cols.saturating_mul(rows)
    }

    /// VTT cue interval in seconds for a given media duration
    #[cfg(test)]
    pub fn vtt_interval_secs(self, duration_secs: f64) -> f64 {
        let frames = self.target_frame_count() as f64;
        if !duration_secs.is_finite() || duration_secs <= 0.0 || frames <= 0.0 {
            return 0.0;
        }
        duration_secs / frames
    }
}

fn deserialize_thumbnail_density<'de, D>(deserializer: D) -> Result<ThumbnailDensity, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(s) => ThumbnailDensity::parse_lenient(&s),
        serde_json::Value::Null => ThumbnailDensity::Medium,
        _ => ThumbnailDensity::Medium,
    })
}

/// A malformed entry becomes a blank rule: it is skipped and reported by
/// `first_rule_error` instead of resetting every setting
fn deserialize_number_rules<'de, D>(
    deserializer: D,
) -> Result<Vec<crate::number_rules::NumberRule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let items = match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Null => Vec::new(),
        other => vec![other],
    };
    Ok(items
        .into_iter()
        .map(|item| serde_json::from_value(item).unwrap_or_default())
        .collect())
}

/// Per-source enable / priority / throttle (#97).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScraperSourceSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Lower number = higher priority when choosing scrape order.
    #[serde(default)]
    pub priority: u32,
    /// Delay between requests to this source in milliseconds.
    #[serde(default = "default_request_interval_ms")]
    pub request_interval_ms: u64,
}

impl ScraperSourceSettings {
    pub fn normalize_for_save(&mut self) {
        self.request_interval_ms = clamp_request_interval_ms(self.request_interval_ms);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub scan_directories: Vec<String>,
    #[serde(default)]
    pub avdc_path: String,
    #[serde(default = "default_stashdb_url")]
    pub stashdb_url: String,
    /// StashDB / stash-box GraphQL ApiKey header value (local settings.json only).
    #[serde(default)]
    pub stashdb_api_key: String,
    #[serde(default = "default_theporndb_url")]
    pub theporndb_url: String,
    /// ThePornDB REST Bearer token (local settings.json only; query wired in #103).
    #[serde(default)]
    pub theporndb_api_token: String,
    #[serde(default = "default_avdc_source")]
    pub avdc_source: ScraperSourceSettings,
    #[serde(default = "default_stashdb_source")]
    pub stashdb_source: ScraperSourceSettings,
    #[serde(default = "default_theporndb_source")]
    pub theporndb_source: ScraperSourceSettings,
    #[serde(default = "default_output_template")]
    pub output_template: String,
    /// Absolute root for relative output templates (#124).
    /// When empty relative templates still resolve against the source parent.
    #[serde(default)]
    pub organize_output_root: String,
    /// Paths excluded from organize preview and one-click organize (#124).
    #[serde(default)]
    pub organize_exclude_paths: Vec<String>,
    /// Max Hamming distance for near-phash suspected matches (default 4).
    /// Env `IDAM_NEAR_PHASH_MAX_DISTANCE` overrides at resolve time.
    #[serde(default = "default_near_phash_max_distance_setting")]
    pub near_phash_max_distance: u32,
    /// Optional override for SQLite backup directory (#111). Empty = app_data/backups
    #[serde(default)]
    pub backup_dir: String,
    /// Keep the newest N backup files (minimum 1, default 10)
    #[serde(default = "default_backup_retention_count")]
    pub backup_retention_count: u32,
    /// off / onStartup / daily automatic backup
    #[serde(default = "default_backup_schedule")]
    pub backup_schedule: BackupSchedule,
    /// UTC millis since epoch of the last successful automatic backup
    #[serde(default)]
    pub last_auto_backup_at_ms: Option<u64>,
    /// Scan: compute perceptual hash (default true) (#96)
    #[serde(default = "default_true")]
    pub scan_compute_phash: bool,
    /// Scan: extract cover thumbnail (default true) (#96)
    #[serde(default = "default_true")]
    pub scan_generate_cover: bool,
    /// Scan / pipeline preview: generate sprite sheet (default true) (#96)
    #[serde(default = "default_true")]
    pub scan_generate_sprite: bool,
    /// Sprite / VTT frame density: low / medium / high (default medium) (#75)
    #[serde(
        default = "default_thumbnail_density",
        deserialize_with = "deserialize_thumbnail_density"
    )]
    pub thumbnail_density: ThumbnailDensity,
    /// Skip cover / sprite / VTT when free disk MB is below this (0 disables) (#75)
    #[serde(default = "default_min_free_disk_mb")]
    pub min_free_disk_mb: u64,
    /// Task queue worker concurrency persisted in settings (env may override)
    #[serde(default = "default_queue_concurrency")]
    pub queue_concurrency: u32,
    /// Max attempts per queue job (env may override)
    #[serde(default = "default_queue_max_attempts")]
    pub queue_max_attempts: u32,
    /// Exclude rules for scan walk (extensions like `.part` or globs) (#96)
    #[serde(default)]
    pub scan_exclude_patterns: Vec<String>,
    /// When true force-rescan all files; when false skip unchanged library rows (#96)
    #[serde(default = "default_false")]
    pub scan_force_rescan: bool,
    /// Default library layout when the user has no localStorage override (#98)
    #[serde(default = "default_library_view")]
    pub default_library_view: LibraryViewMode,
    /// Default library page size when URL does not specify pageSize (#98)
    #[serde(default = "default_page_size")]
    pub default_page_size: u32,
    /// Application log verbosity (#98)
    #[serde(default = "default_log_level")]
    pub log_level: LogLevel,
    /// Write application logs under app_data/logs/ (#98)
    #[serde(default = "default_log_to_file")]
    pub log_to_file: bool,
    /// Send errors without private text to the developers (default off) (#81)
    #[serde(default)]
    pub error_reports_enabled: bool,
    /// Start watching the scan directories when the program opens (default off)
    #[serde(default)]
    pub watch_on_startup: bool,
    /// Look for new releases of followed names once a day (default off) (#78)
    #[serde(default)]
    pub follow_check_daily: bool,
    /// Look up subtitles on subtitlecat.com when asked to (default off) (#84)
    #[serde(default)]
    pub subtitlecat_enabled: bool,
    /// User number rules, tried in order before the built-in ones (#80)
    #[serde(default, deserialize_with = "deserialize_number_rules")]
    pub number_rules: Vec<crate::number_rules::NumberRule>,
    /// Let AI assistants on this computer use the MCP interface (default off)
    #[serde(default)]
    pub ai_access_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            scan_directories: Vec::new(),
            avdc_path: String::new(),
            stashdb_url: default_stashdb_url(),
            stashdb_api_key: String::new(),
            theporndb_url: default_theporndb_url(),
            theporndb_api_token: String::new(),
            avdc_source: default_avdc_source(),
            stashdb_source: default_stashdb_source(),
            theporndb_source: default_theporndb_source(),
            output_template: default_output_template(),
            organize_output_root: String::new(),
            organize_exclude_paths: Vec::new(),
            near_phash_max_distance: default_near_phash_max_distance_setting(),
            backup_dir: String::new(),
            backup_retention_count: default_backup_retention_count_value,
            backup_schedule: BackupSchedule::Off,
            last_auto_backup_at_ms: None,
            scan_compute_phash: true,
            scan_generate_cover: true,
            scan_generate_sprite: true,
            thumbnail_density: ThumbnailDensity::Medium,
            min_free_disk_mb: default_min_free_disk_mb_value,
            queue_concurrency: default_queue_concurrency_value,
            queue_max_attempts: default_queue_max_attempts_value,
            scan_exclude_patterns: Vec::new(),
            scan_force_rescan: false,
            default_library_view: LibraryViewMode::Grid,
            default_page_size: default_page_size_value,
            log_level: LogLevel::Info,
            log_to_file: false,
            error_reports_enabled: false,
            watch_on_startup: false,
            follow_check_daily: false,
            subtitlecat_enabled: false,
            number_rules: Vec::new(),
            ai_access_enabled: false,
        }
    }
}

impl AppSettings {
    /// Effective near-phash threshold (env wins over this setting).
    pub fn effective_near_phash_max_distance(&self) -> u32 {
        crate::phash::resolve_near_phash_max_distance(Some(self.near_phash_max_distance))
    }

    /// Effective queue concurrency (env wins over this setting).
    pub fn effective_queue_concurrency(&self) -> u32 {
        resolve_queue_concurrency(Some(self.queue_concurrency))
    }

    /// Effective queue max attempts (env wins over this setting).
    pub fn effective_queue_max_attempts(&self) -> u32 {
        resolve_queue_max_attempts(Some(self.queue_max_attempts))
    }

    /// Normalize fields before persist.
    pub fn normalize_for_save(&mut self) {
        self.near_phash_max_distance =
            clamp_near_phash_max_distance(self.near_phash_max_distance);
        self.avdc_source.normalize_for_save();
        self.stashdb_source.normalize_for_save();
        self.theporndb_source.normalize_for_save();
        // Prefer GraphQL endpoint when legacy base URL is still configured
        let trimmed = self.stashdb_url.trim().trim_end_matches('/');
        if trimmed.eq_ignore_ascii_case(legacy_stashdb_base_url) {
            self.stashdb_url = default_stashdb_url();
        }
        if self.avdc_source.priority == 0 {
            self.avdc_source.priority = default_avdc_priority();
        }
        if self.stashdb_source.priority == 0 {
            self.stashdb_source.priority = default_stashdb_priority();
        }
        if self.theporndb_source.priority == 0 {
            self.theporndb_source.priority = default_theporndb_priority();
        }
        self.organize_output_root = self.organize_output_root.trim().to_string();
        if !self.organize_output_root.is_empty() {
            self.organize_output_root =
                crate::path_template::normalize_db_path(&self.organize_output_root);
        }
        self.organize_exclude_paths = self
            .organize_exclude_paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(crate::path_template::normalize_db_path)
            .collect();
        self.organize_exclude_paths.sort();
        self.organize_exclude_paths.dedup();
        self.backup_dir = self.backup_dir.trim().to_string();
        if !self.backup_dir.is_empty() {
            self.backup_dir = crate::path_template::normalize_db_path(&self.backup_dir);
        }
        self.backup_retention_count = clamp_backup_retention_count(self.backup_retention_count);
        self.queue_concurrency = clamp_queue_concurrency(self.queue_concurrency);
        self.queue_max_attempts = clamp_queue_max_attempts(self.queue_max_attempts);
        self.scan_exclude_patterns = self
            .scan_exclude_patterns
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        self.scan_exclude_patterns.sort();
        self.scan_exclude_patterns.dedup();
        for rule in &mut self.number_rules {
            rule.pattern = rule.pattern.trim().to_string();
            rule.format = rule.format.trim().to_string();
        }
        self.default_page_size = clamp_default_page_size(self.default_page_size);
        self.log_level = clamp_log_level(self.log_level);
        self.min_free_disk_mb = clamp_min_free_disk_mb(self.min_free_disk_mb);
    }

    /// Base directory for relative `output_template` rendering (#124)
    ///
    /// Uses `organize_output_root` when set so the same studio shares one folder
    /// Falls back to the source file parent when the root is empty
    pub fn organize_base_dir_for(&self, source: &std::path::Path) -> std::path::PathBuf {
        let root = self.organize_output_root.trim();
        if !root.is_empty() {
            return std::path::PathBuf::from(crate::path_template::normalize_db_path(root));
        }
        source
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    }

    /// True when `path` sits under any configured organize exclude path (#124)
    pub fn is_organize_path_excluded(&self, path: &str) -> bool {
        crate::path_template::path_is_under_any(path, &self.organize_exclude_paths)
    }

    /// Enabled sources ordered by ascending priority then stable name.
    pub fn ordered_enabled_sources(&self) -> Vec<&'static str> {
        let mut rows: Vec<(u32, &str)> = Vec::new();
        if self.avdc_source.enabled {
            rows.push((self.avdc_source.priority, "avdc"));
        }
        if self.stashdb_source.enabled {
            rows.push((self.stashdb_source.priority, "stashdb"));
        }
        if self.theporndb_source.enabled {
            rows.push((self.theporndb_source.priority, "theporndb"));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        rows.into_iter().map(|(_, name)| name).collect()
    }
}

impl AppSettings {
    /// Has the path or key it is asked with. Whether it is enabled is another matter
    pub(crate) fn source_is_set_up(&self, source: &str) -> bool {
        let needed = match source {
            "avdc" => &self.avdc_path,
            "stashdb" => &self.stashdb_api_key,
            "theporndb" => &self.theporndb_api_token,
            _ => return false,
        };
        !needed.trim().is_empty()
    }

    pub(crate) fn has_usable_source(&self) -> bool {
        self.ordered_enabled_sources().iter().any(|source| self.source_is_set_up(source))
    }
}

/// Some Windows editors put a byte order mark in front of a correct file
pub(crate) fn strip_bom(raw: &[u8]) -> &[u8] {
    raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)
}

fn parse_settings(raw: &[u8]) -> serde_json::Result<AppSettings> {
    serde_json::from_slice(strip_bom(raw))
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(app_data_dir: &Path) -> Self {
        Self {
            path: app_data_dir.join(settings_filename),
        }
    }

    /// Parent directory of settings.json (app data dir)
    pub fn app_data_dir(&self) -> &Path {
        self.path.parent().unwrap_or_else(|| Path::new("."))
    }

    fn temp_path(&self) -> PathBuf {
        self.path.with_extension(settings_temp_extension)
    }

    fn backup_path(&self) -> PathBuf {
        self.path.with_extension(settings_backup_extension)
    }

    /// There while the settings cannot be read, also after a restart. If the file is gone by
    /// then, this is no new installation and the defaults are not what the user wants
    fn unreadable_mark(&self) -> PathBuf {
        self.path.with_extension(settings_unreadable_extension)
    }

    /// Set a settings file aside that cannot be read, so defaults apply again.
    /// Only when the user asks: until then nothing may run on default rules.
    /// `None` when the file is already gone.
    pub fn set_broken_file_aside(&self) -> Result<Option<PathBuf>> {
        if self.load().is_ok() {
            anyhow::bail!("設定檔現在可以讀取，沒有重設");
        }
        // An earlier copy may hold the only API keys left
        let mut backup_path = self.backup_path();
        let mut n = 2;
        while backup_path.exists() {
            backup_path = self.path.with_extension(format!("{settings_backup_extension}{n}"));
            n += 1;
        }
        let kept = match fs::rename(&self.path, &backup_path) {
            Ok(()) => Some(backup_path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("無法把設定檔改名為 {}", backup_path.display()))
            }
        };
        self.forget_unreadable()?;
        Ok(kept)
    }

    /// Never deletes the current file: a failed save must leave the old settings
    fn replace_atomically(&self, temp_path: &Path) -> Result<()> {
        let mut renamed = fs::rename(temp_path, &self.path);
        for _ in 0..5 {
            if renamed.is_ok() {
                break;
            }
            // Windows: an antivirus scan can hold the file open for a moment
            std::thread::sleep(std::time::Duration::from_millis(50));
            renamed = fs::rename(temp_path, &self.path);
        }
        renamed.with_context(|| format!("Failed to replace settings at {}", self.path.display()))
    }

    fn forget_unreadable(&self) -> Result<()> {
        let mark = self.unreadable_mark();
        if mark.exists() {
            fs::remove_file(&mark)
                .with_context(|| format!("Failed to remove {}", mark.display()))?;
        }
        Ok(())
    }

    pub fn load(&self) -> Result<AppSettings> {
        let loaded = self.read_file();
        let noted = match &loaded {
            Ok(_) => self.forget_unreadable(),
            Err(_) => fs::write(self.unreadable_mark(), "").map_err(Into::into),
        };
        if let Err(e) = noted {
            crate::app_log::warn(&format!("settings: {e:#}"));
        }
        loaded
    }

    /// Like [`Self::load`] for the command line tool, which only looks: the note that the
    /// file cannot be read is left to the app
    pub(crate) fn read_file(&self) -> Result<AppSettings> {
        let content = match fs::read(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if self.unreadable_mark().exists() {
                    anyhow::bail!(
                        "設定檔先前無法讀取，現在不見了：{}。請放回正確的設定檔，或到「設定」重設",
                        self.path.display()
                    );
                }
                return Ok(AppSettings::default());
            }
            read => read
                .with_context(|| format!("Failed to read settings from {}", self.path.display()))?,
        };
        // The parser's own message can quote a key, so only say where it stopped
        parse_settings(&content).map_err(|e| {
            anyhow::anyhow!(
                "設定檔內容有誤（第 {} 行第 {} 個字附近）：{}",
                e.line(),
                e.column(),
                self.path.display()
            )
        })
    }

    pub fn save(&self, settings: &AppSettings) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create settings directory {}", parent.display())
            })?;
        }

        let mut normalized = settings.clone();
        normalized.normalize_for_save();

        let content =
            serde_json::to_string_pretty(&normalized).context("Failed to serialize settings")?;
        let temp_path = self.temp_path();

        // On disk before the rename, or a power cut can leave an empty settings file
        let written = fs::File::create(&temp_path).and_then(|mut file| {
            file.write_all(content.as_bytes())?;
            file.sync_all()
        });
        if let Err(write_err) = written {
            let _ = fs::remove_file(&temp_path);
            return Err(write_err).with_context(|| {
                format!("Failed to write temp settings to {}", temp_path.display())
            });
        }

        if let Err(replace_err) = self.replace_atomically(&temp_path) {
            let _ = fs::remove_file(&temp_path);
            return Err(replace_err);
        }

        // Keys live in settings.json restrict to owner read/write on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&self.path, perms).with_context(|| {
                format!(
                    "Failed to set settings permissions on {}",
                    self.path.display()
                )
            })?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[allow(non_upper_case_globals)]
    static test_counter: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = test_counter.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "intelligent_dam_{}_{}_{}_{}",
            label,
            std::process::id(),
            nanos,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn malformed_number_rules_keep_other_settings() {
        let dir = unique_temp_dir("number_rules");
        let store = SettingsStore::new(&dir);
        let raw = r#"{"scanDirectories":["/media"],"avdcPath":"","stashdbUrl":"",
            "outputTemplate":"{{number}}.{{ext}}",
            "numberRules":[{"pattern":"A(\\d+)","format":"$1"},{"pattern":5}]}"#;
        fs::write(dir.join(settings_filename), raw).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.scan_directories, vec!["/media".to_string()]);
        assert_eq!(loaded.number_rules.len(), 2);
        assert_eq!(loaded.number_rules[0].format, "$1");
        let error = crate::number_rules::first_rule_error(&loaded.number_rules).unwrap();
        assert!(error.contains("第 2 條"), "{error}");
        store.save(&loaded).unwrap();
        assert_eq!(store.load().unwrap().number_rules, loaded.number_rules);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_returns_defaults_when_missing() {
        let dir = unique_temp_dir("missing");
        let store = SettingsStore::new(&dir);
        let settings = store.load().unwrap();
        assert_eq!(settings, AppSettings::default());
        assert!(
            settings.output_template.contains("{{ext}}"),
            "default template should use {{{{ext}}}} got {}",
            settings.output_template
        );
        assert_eq!(settings.stashdb_url, default_stashdb_graphql_url);
        assert!(!settings.theporndb_source.enabled);
        assert!(settings.avdc_source.enabled);
        assert!(settings.stashdb_source.enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = unique_temp_dir("roundtrip");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.scan_directories = vec!["/videos".to_string(), "/clips".to_string()];
        settings.avdc_path = "/opt/avdc.py".to_string();
        settings.stashdb_url = "https://example.test/graphql".to_string();
        settings.stashdb_api_key = "stash-secret".to_string();
        settings.theporndb_url = "https://api.theporndb.net".to_string();
        settings.theporndb_api_token = "tpdb-secret".to_string();
        settings.avdc_source.enabled = false;
        settings.avdc_source.priority = 5;
        settings.stashdb_source.request_interval_ms = 2500;
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 1;
        settings.output_template = "{{title}}.mp4".to_string();
        settings.organize_output_root = "/library/organized".to_string();
        settings.organize_exclude_paths =
            vec!["/library/games".to_string(), " /library/tmp ".to_string()];
        settings.near_phash_max_distance = 3;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        // N1: compare against the normalized expected snapshot
        let mut expected = settings.clone();
        expected.normalize_for_save();
        assert_eq!(loaded, expected);
        assert!(loaded.is_organize_path_excluded("/library/games/foo.mp4"));
        assert!(!loaded.is_organize_path_excluded("/library/clips/foo.mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_legacy_json_missing_organize_fields_uses_defaults() {
        // N2: old settings.json without organizeOutputRoot / organizeExcludePaths
        let dir = unique_temp_dir("legacy_organize");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org/graphql","outputTemplate":"{{studio}}/{{title}}.{{ext}}"}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.organize_output_root, "");
        assert!(loaded.organize_exclude_paths.is_empty());
        assert_eq!(loaded.output_template, "{{studio}}/{{title}}.{{ext}}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn organize_base_dir_prefers_configured_root() {
        let mut settings = AppSettings::default();
        let source = std::path::Path::new("/inbox/a/clip.mp4");
        assert_eq!(
            settings.organize_base_dir_for(source),
            std::path::PathBuf::from("/inbox/a")
        );
        settings.organize_output_root = "/library/root".to_string();
        assert_eq!(
            settings.organize_base_dir_for(source),
            std::path::PathBuf::from(crate::path_template::normalize_db_path("/library/root"))
        );
    }

    #[test]
    fn save_uses_atomic_temp_then_rename() {
        let dir = unique_temp_dir("atomic");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.avdc_path = "/atomic/avdc.py".to_string();
        store.save(&settings).unwrap();

        let settings_path = dir.join(settings_filename);
        let temp_path = settings_path.with_extension(settings_temp_extension);
        assert!(settings_path.exists());
        assert!(!temp_path.exists());

        let on_disk = fs::read_to_string(&settings_path).unwrap();
        let parsed: AppSettings = serde_json::from_str(&on_disk).unwrap();
        assert_eq!(parsed.avdc_path, "/atomic/avdc.py");

        // Second save should still replace cleanly without leaving tmp
        settings.avdc_path = "/atomic/avdc2.py".to_string();
        store.save(&settings).unwrap();
        assert!(settings_path.exists());
        assert!(!temp_path.exists());
        let loaded = store.load().unwrap();
        assert_eq!(loaded.avdc_path, "/atomic/avdc2.py");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_replace_keeps_the_current_settings() {
        let dir = unique_temp_dir("replace_fails");
        let store = SettingsStore::new(&dir);
        store.save(&AppSettings::default()).unwrap();
        store
            .replace_atomically(&dir.join("never-written.tmp"))
            .expect_err("nothing to move into place");
        assert!(dir.join(settings_filename).is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Moving files by default rules because of a lost comma is worse than stopping
    #[test]
    fn load_refuses_a_broken_file_and_leaves_it_alone() {
        let dir = unique_temp_dir("corrupt");
        let store = SettingsStore::new(&dir);
        let path = dir.join(settings_filename);
        store.save(&AppSettings::default()).unwrap();
        let good = fs::read_to_string(&path).unwrap();
        for bad in [
            good.replacen(',', "", 1),
            good.replace("\"grid\"", "\"hologram\""),
            "\0".repeat(good.len()),
        ] {
            assert_ne!(bad, good);
            fs::write(&path, &bad).unwrap();
            let error = store.load().expect_err("broken").to_string();
            assert!(error.contains(settings_filename), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
            assert!(!store.backup_path().exists());
        }
        // Resetting keeps every broken file, and never touches a good one
        assert_eq!(store.set_broken_file_aside().unwrap(), Some(store.backup_path()));
        assert_eq!(store.load().unwrap(), AppSettings::default());
        store.set_broken_file_aside().expect_err("nothing is broken");
        fs::write(&path, "[1]").unwrap();
        let second = store.set_broken_file_aside().unwrap().unwrap();
        assert_ne!(second, store.backup_path());
        assert_eq!(fs::read_to_string(second).unwrap(), "[1]");
        assert_eq!(fs::read(store.backup_path()).unwrap(), vec![0; good.len()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_that_disappears_does_not_mean_defaults() {
        let dir = unique_temp_dir("gone");
        let path = dir.join(settings_filename);
        // Another store each time, as after a restart
        let load = || SettingsStore::new(&dir).load();
        assert_eq!(load().unwrap(), AppSettings::default(), "a new installation");
        let mine = AppSettings { avdc_path: "/mine".to_string(), ..AppSettings::default() };
        let break_and_delete = || {
            fs::write(&path, "{broken").unwrap();
            load().expect_err("broken");
            fs::remove_file(&path).unwrap();
            for _ in 0..2 {
                assert!(load().expect_err("gone").to_string().contains("不見了"));
            }
        };

        break_and_delete();
        SettingsStore::new(&dir).save(&mine).unwrap();
        assert_eq!(load().unwrap().avdc_path, "/mine");
        fs::remove_file(&path).unwrap();
        assert_eq!(load().unwrap(), AppSettings::default(), "it could be read until then");

        break_and_delete();
        assert_eq!(SettingsStore::new(&dir).set_broken_file_aside().unwrap(), None);
        assert_eq!(load().unwrap(), AppSettings::default(), "the user asked for them");

        // Repaired by hand
        fs::write(&path, "{broken").unwrap();
        load().expect_err("broken");
        fs::write(&path, "{}").unwrap();
        load().unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing is left behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_accepts_a_byte_order_mark() {
        let dir = unique_temp_dir("bom");
        let store = SettingsStore::new(&dir);
        let settings = AppSettings {
            stashdb_api_key: "kept".to_string(),
            ..AppSettings::default()
        };
        store.save(&settings).unwrap();
        let path = dir.join(settings_filename);
        let good = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("\u{feff}{good}")).unwrap();
        assert_eq!(store.load().unwrap().stashdb_api_key, "kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_legacy_json_without_near_phash_uses_default() {
        let dir = unique_temp_dir("legacy_phash");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org","outputTemplate":"{{ext}}"}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.near_phash_max_distance,
            crate::phash::default_near_phash_max_distance
        );
        assert!(loaded.stashdb_api_key.is_empty());
        assert!(loaded.theporndb_api_token.is_empty());
        assert!(loaded.avdc_source.enabled);
        assert_eq!(loaded.avdc_source.priority, 1);
        assert_eq!(loaded.theporndb_url, default_theporndb_url_value);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_clamps_near_phash_max_distance() {
        let dir = unique_temp_dir("clamp_phash");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.near_phash_max_distance = 99;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.near_phash_max_distance, 32);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_rewrites_legacy_stashdb_base_url_to_graphql() {
        let dir = unique_temp_dir("legacy_stashdb");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.stashdb_url = "https://stashdb.org".to_string();
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.stashdb_url, default_stashdb_graphql_url);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_clamps_request_interval() {
        let dir = unique_temp_dir("clamp_interval");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.stashdb_source.request_interval_ms = 999_999;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.stashdb_source.request_interval_ms, max_request_interval_ms);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordered_enabled_sources_sorts_by_priority() {
        let mut settings = AppSettings::default();
        settings.avdc_source.enabled = true;
        settings.avdc_source.priority = 3;
        settings.stashdb_source.enabled = true;
        settings.stashdb_source.priority = 1;
        settings.theporndb_source.enabled = true;
        settings.theporndb_source.priority = 2;
        assert_eq!(
            settings.ordered_enabled_sources(),
            vec!["stashdb", "theporndb", "avdc"]
        );
    }

    #[test]
    fn redact_secrets_masks_keys() {
        let text = "failed Authorization Bearer tpdb-secret and ApiKey stash-secret";
        let redacted = redact_secrets(text, &["tpdb-secret", "stash-secret"]);
        assert!(!redacted.contains("tpdb-secret"));
        assert!(!redacted.contains("stash-secret"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn sanitize_error_message_masks_auth_headers_without_known_secret() {
        let text = "upstream said Authorization: Bearer abc.def.ghi ApiKey: xyz-999";
        let sanitized = sanitize_error_message(text, &[]);
        assert!(!sanitized.contains("abc.def.ghi"));
        assert!(!sanitized.contains("xyz-999"));
        assert!(sanitized.contains("[REDACTED]"));
    }

    #[test]
    fn public_settings_snapshot_never_exposes_secrets() {
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = "stash-plain".to_string();
        settings.theporndb_api_token = "tpdb-plain".to_string();
        let (public, has_stash, has_tpdb) = public_settings_snapshot(&settings);
        assert!(has_stash);
        assert!(has_tpdb);
        assert!(public.stashdb_api_key.is_empty());
        assert!(public.theporndb_api_token.is_empty());
        let json = serde_json::to_string(&public).unwrap();
        assert!(!json.contains("stash-plain"));
        assert!(!json.contains("tpdb-plain"));
    }

    #[test]
    fn merge_secret_fields_keeps_empty_and_honors_clear() {
        let existing = {
            let mut s = AppSettings::default();
            s.stashdb_api_key = "keep-stash".to_string();
            s.theporndb_api_token = "keep-tpdb".to_string();
            s
        };
        let mut incoming = AppSettings::default();
        incoming.stashdb_api_key.clear();
        incoming.theporndb_api_token.clear();
        merge_secret_fields_on_save(&mut incoming, &existing, false, false);
        assert_eq!(incoming.stashdb_api_key, "keep-stash");
        assert_eq!(incoming.theporndb_api_token, "keep-tpdb");

        let mut wipe = AppSettings::default();
        wipe.stashdb_api_key = "ignored".to_string();
        merge_secret_fields_on_save(&mut wipe, &existing, true, true);
        assert!(wipe.stashdb_api_key.is_empty());
        assert!(wipe.theporndb_api_token.is_empty());

        let mut replace = AppSettings::default();
        replace.stashdb_api_key = "new-stash".to_string();
        replace.theporndb_api_token = "new-tpdb".to_string();
        merge_secret_fields_on_save(&mut replace, &existing, false, false);
        assert_eq!(replace.stashdb_api_key, "new-stash");
        assert_eq!(replace.theporndb_api_token, "new-tpdb");
    }

    #[test]
    fn ui_and_log_defaults_roundtrip_and_clamp() {
        let dir = unique_temp_dir("ui_log_defaults");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        assert_eq!(settings.default_library_view, LibraryViewMode::Grid);
        assert_eq!(settings.default_page_size, default_page_size_value);
        assert_eq!(settings.log_level, LogLevel::Info);
        assert!(!settings.log_to_file);

        settings.default_library_view = LibraryViewMode::Wall;
        settings.default_page_size = 999;
        settings.log_level = LogLevel::Debug;
        settings.log_to_file = true;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.default_library_view, LibraryViewMode::Wall);
        assert_eq!(loaded.default_page_size, max_page_size_value);
        assert_eq!(loaded.log_level, LogLevel::Debug);
        assert!(loaded.log_to_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_missing_ui_log_fields_uses_defaults() {
        let dir = unique_temp_dir("legacy_ui_log");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org/graphql","outputTemplate":"{{ext}}"}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.default_library_view, LibraryViewMode::Grid);
        assert_eq!(loaded.default_page_size, default_page_size_value);
        assert_eq!(loaded.log_level, LogLevel::Info);
        assert!(!loaded.log_to_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamp_default_page_size_bounds() {
        assert_eq!(clamp_default_page_size(5), min_page_size_value);
        assert_eq!(clamp_default_page_size(40), 40);
        assert_eq!(clamp_default_page_size(999), max_page_size_value);
    }

    #[test]
    fn library_view_and_log_level_serde_roundtrip() {
        let view = serde_json::to_string(&LibraryViewMode::Wall).unwrap();
        assert_eq!(view, "\"wall\"");
        let parsed: LibraryViewMode = serde_json::from_str("\"list\"").unwrap();
        assert_eq!(parsed, LibraryViewMode::List);
        assert!(serde_json::from_str::<LibraryViewMode>("\"nope\"").is_err());
        let level: LogLevel = serde_json::from_str("\"trace\"").unwrap();
        assert_eq!(level, LogLevel::Trace);
        assert!(serde_json::from_str::<LogLevel>("\"nope\"").is_err());
    }

    #[test]
    fn keys_persist_in_settings_json_only() {
        let dir = unique_temp_dir("keys_disk");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = "keep-me-local".to_string();
        settings.theporndb_api_token = "also-local".to_string();
        store.save(&settings).unwrap();
        let raw = fs::read_to_string(dir.join(settings_filename)).unwrap();
        assert!(raw.contains("keep-me-local"));
        assert!(raw.contains("also-local"));
        assert!(raw.contains("stashdbApiKey"));
        assert!(raw.contains("theporndbApiToken"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_sets_owner_rw_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_temp_dir("perms_0600");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.stashdb_api_key = "secret".to_string();
        store.save(&settings).unwrap();
        let meta = fs::metadata(dir.join(settings_filename)).unwrap();
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 got {:o}", mode);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_legacy_json_missing_scan_queue_fields_uses_defaults() {
        let dir = unique_temp_dir("legacy_scan_queue");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org/graphql","outputTemplate":"{{ext}}"}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.scan_compute_phash);
        assert!(loaded.scan_generate_cover);
        assert!(loaded.scan_generate_sprite);
        assert_eq!(loaded.queue_concurrency, default_queue_concurrency_value);
        assert_eq!(loaded.queue_max_attempts, default_queue_max_attempts_value);
        assert!(loaded.scan_exclude_patterns.is_empty());
        assert!(!loaded.scan_force_rescan);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_clamps_queue_concurrency_and_max_attempts() {
        let dir = unique_temp_dir("clamp_queue");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.queue_concurrency = 99;
        settings.queue_max_attempts = 0;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.queue_concurrency, max_queue_concurrency);
        assert_eq!(loaded.queue_max_attempts, min_queue_max_attempts);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_queue_values_prefer_env_override() {
        assert_eq!(
            resolve_queue_concurrency_from(Some(4), Some(8)),
            8
        );
        assert_eq!(
            resolve_queue_concurrency_from(Some(4), None),
            4
        );
        assert_eq!(
            resolve_queue_max_attempts_from(Some(5), Some(2)),
            2
        );
        assert_eq!(
            resolve_queue_max_attempts_from(None, None),
            default_queue_max_attempts_value
        );
    }

    #[test]
    fn scan_exclude_matches_extension_and_glob_case_insensitive() {
        let patterns = vec![
            ".part".to_string(),
            "**/samples/**".to_string(),
            "*.sample.*".to_string(),
        ];
        let root = std::path::Path::new("/videos");
        assert!(path_matches_scan_exclude_under_root(
            std::path::Path::new("/videos/clip.PART"),
            root,
            &patterns
        ));
        assert!(path_matches_scan_exclude_under_root(
            std::path::Path::new("/videos/samples/a.mp4"),
            root,
            &patterns
        ));
        assert!(path_matches_scan_exclude_under_root(
            std::path::Path::new("/videos/foo.sample.mp4"),
            root,
            &patterns
        ));
        assert!(!path_matches_scan_exclude_under_root(
            std::path::Path::new("/videos/keep.mp4"),
            root,
            &patterns
        ));
        // Absolute-root name must not exclude the whole library via glob
        let compiled = compile_scan_exclude_patterns(&["**/videos/**".to_string()]);
        assert!(!path_matches_compiled_scan_exclude(
            std::path::Path::new("/videos/keep.mp4"),
            Some(root),
            &compiled
        ));
        // Extension still matches without a root
        assert!(path_matches_scan_exclude(
            std::path::Path::new("/videos/clip.PART"),
            &patterns
        ));
    }

    #[test]
    fn save_and_load_scan_queue_roundtrip() {
        let dir = unique_temp_dir("scan_queue_roundtrip");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.scan_compute_phash = false;
        settings.scan_generate_cover = false;
        settings.scan_generate_sprite = true;
        settings.queue_concurrency = 4;
        settings.queue_max_attempts = 5;
        settings.scan_exclude_patterns =
            vec![".tmp".to_string(), " **/samples/** ".to_string()];
        settings.scan_force_rescan = true;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        let mut expected = settings.clone();
        expected.normalize_for_save();
        assert_eq!(loaded, expected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_density_and_min_free_disk_defaults() {
        let settings = AppSettings::default();
        assert_eq!(settings.thumbnail_density, ThumbnailDensity::Medium);
        assert_eq!(settings.min_free_disk_mb, default_min_free_disk_mb_value);
        assert_eq!(ThumbnailDensity::Low.sprite_grid(), (5, 5));
        assert_eq!(ThumbnailDensity::Medium.sprite_grid(), (10, 10));
        assert_eq!(ThumbnailDensity::High.sprite_grid(), (10, 15));
        assert_eq!(ThumbnailDensity::Low.target_frame_count(), 25);
        assert_eq!(ThumbnailDensity::Medium.target_frame_count(), 100);
        assert_eq!(ThumbnailDensity::High.target_frame_count(), 150);
        assert!((ThumbnailDensity::Medium.vtt_interval_secs(100.0) - 1.0).abs() < f64::EPSILON);
        assert!((ThumbnailDensity::Low.vtt_interval_secs(100.0) - 4.0).abs() < f64::EPSILON);
    }

    #[test]
    fn thumbnail_density_unknown_string_falls_back_without_failing_load() {
        let dir = unique_temp_dir("density_unknown");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org/graphql","outputTemplate":"{{ext}}","thumbnailDensity":"ultra","minFreeDiskMb":250}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.thumbnail_density, ThumbnailDensity::Medium);
        assert_eq!(loaded.min_free_disk_mb, 250);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_missing_density_and_disk_uses_defaults() {
        let dir = unique_temp_dir("legacy_density_disk");
        let store = SettingsStore::new(&dir);
        fs::write(
            dir.join(settings_filename),
            r#"{"scanDirectories":[],"avdcPath":"","stashdbUrl":"https://stashdb.org/graphql","outputTemplate":"{{ext}}"}"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.thumbnail_density, ThumbnailDensity::Medium);
        assert_eq!(loaded.min_free_disk_mb, default_min_free_disk_mb_value);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_clamps_min_free_disk_mb_and_roundtrips_density() {
        let dir = unique_temp_dir("clamp_disk_density");
        let store = SettingsStore::new(&dir);
        let mut settings = AppSettings::default();
        settings.min_free_disk_mb = u64::MAX;
        settings.thumbnail_density = ThumbnailDensity::High;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.min_free_disk_mb, max_min_free_disk_mb);
        assert_eq!(loaded.thumbnail_density, ThumbnailDensity::High);
        settings.min_free_disk_mb = 0;
        settings.thumbnail_density = ThumbnailDensity::Low;
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.min_free_disk_mb, 0);
        assert_eq!(loaded.thumbnail_density, ThumbnailDensity::Low);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_density_serde_roundtrip_and_lenient_parse() {
        assert_eq!(
            serde_json::to_string(&ThumbnailDensity::Low).unwrap(),
            "\"low\""
        );
        assert_eq!(ThumbnailDensity::parse_lenient("HIGH"), ThumbnailDensity::High);
        assert_eq!(
            ThumbnailDensity::parse_lenient("nope"),
            ThumbnailDensity::Medium
        );
        assert_eq!(clamp_min_free_disk_mb(0), 0);
        assert_eq!(clamp_min_free_disk_mb(500), 500);
        assert_eq!(clamp_min_free_disk_mb(u64::MAX), max_min_free_disk_mb);
    }

    #[test]
    fn theporndb_url_https_is_ok() {
        assert!(theporndb_url_insecure_scheme_warning("https://api.theporndb.net").is_none());
        assert!(theporndb_url_insecure_scheme_warning("HTTPS://api.theporndb.net/v1").is_none());
        assert!(theporndb_url_insecure_scheme_warning("").is_none());
        assert!(theporndb_url_insecure_scheme_warning("   ").is_none());
    }

    #[test]
    fn theporndb_url_non_https_remote_warns() {
        let msg = theporndb_url_insecure_scheme_warning("http://api.theporndb.net")
            .expect("http remote should warn");
        assert_eq!(msg, theporndb_insecure_url_warning);
        // Message may mention Bearer conceptually but must never embed secret values
        assert!(!msg.contains("tpdb-secret"));
        assert!(!msg.contains("Authorization:"));
        assert!(theporndb_url_insecure_scheme_warning("http://evil.example/path").is_some());
        assert!(theporndb_url_insecure_scheme_warning("ftp://files.example").is_some());
    }

    #[test]
    fn theporndb_url_loopback_allows_non_https() {
        assert!(theporndb_url_insecure_scheme_warning("http://localhost:8080").is_none());
        assert!(theporndb_url_insecure_scheme_warning("http://127.0.0.1/api").is_none());
        assert!(theporndb_url_insecure_scheme_warning("http://[::1]/").is_none());
        assert!(theporndb_url_insecure_scheme_warning("HTTP://LocalHost").is_none());
        assert!(is_loopback_host(Some("localhost")));
        assert!(is_loopback_host(Some("127.0.0.1")));
        assert!(is_loopback_host(Some("::1")));
        assert!(is_loopback_host(Some("[::1]")));
        assert!(!is_loopback_host(Some("127.0.0.1.evil.test")));
    }

    #[test]
    fn theporndb_url_warning_never_embeds_secrets() {
        let msg = theporndb_insecure_url_warning;
        assert!(!msg.contains("tpdb"));
        assert!(!msg.contains("Authorization"));
        assert!(!msg.contains("api_token"));
        assert!(!msg.contains("ApiKey"));
    }
}
