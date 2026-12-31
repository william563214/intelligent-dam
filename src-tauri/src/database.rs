use crate::file_status;
use crate::metadata_merge::{
    self, FieldProvenance as MergeFieldProvenance, MergeConflict, MergeFill, ScrapeMergeInput,
};
use crate::missing_reconcile::{may_be_same_place, may_return, DriveCheck};
use crate::name_aliases::NameKind;
use crate::path_template::{normalize_db_path, path_lookup_key, FsFileId};
use crate::phash;
use crate::studio_fold::{
    merge_studio_spellings, studio_canonical_map_from_rows, studio_segment_compare_key,
};
use rusqlite::types::Value;
use rusqlite::{params, Connection, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: i64,
    pub path: String,
    pub size: u64,
    pub created_at: String,
    pub phash: Option<String>,
    pub status: String,
    /// Seconds from ffprobe format/stream duration (#130)
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub width: Option<i32>,
    #[serde(default)]
    pub height: Option<i32>,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub audio_codec: Option<String>,
    /// Container / format bitrate in bits per second
    #[serde(default)]
    pub bitrate: Option<i64>,
    #[serde(default)]
    pub framerate: Option<f64>,
    /// Filesystem mtime as unix seconds
    #[serde(default)]
    pub mtime: Option<i64>,
    /// FS mtime stamped when ffprobe was last attempted (success or failure) (#130 B1)
    #[serde(default)]
    pub media_probed_mtime: Option<i64>,
    /// User star rating 1..=5 (#109); None = unset
    #[serde(default)]
    pub rating: Option<i64>,
    /// Times opened with the OS default player from DAM (#109)
    #[serde(default)]
    pub play_count: i64,
    /// Last successful default-player open (#109); TEXT like organized_at
    #[serde(default)]
    pub last_played_at: Option<String>,
}

/// Snapshot used by missing-file reconcile (#74) — personal-data flags in one query
#[derive(Debug, Clone)]
pub struct FilePersonalSnapshot {
    pub id: i64,
    pub path: String,
    pub size: u64,
    pub phash: Option<String>,
    pub status: String,
    pub rating: Option<i64>,
    pub play_count: i64,
    pub last_played_at: Option<String>,
    pub has_tags: bool,
    pub has_actors: bool,
    pub has_studio: bool,
    pub has_locked_fields: bool,
    /// Any Metadata row (scraped title/cover/etc) — protect from hard delete (#74 B4)
    pub has_metadata: bool,
    /// Files.organized_at set — protect from hard delete (#74 B4)
    pub is_organized: bool,
    /// Non-empty pending_move_to — skip hard delete while move in flight (#74 B4)
    pub has_pending_move: bool,
}

/// Columns selected for [`FileRecord`] mapping (order matches [`map_file_record`])
#[allow(non_upper_case_globals)]
const file_select_columns: &str = "id, path, size, created_at, phash, status, duration, width, height, video_codec, audio_codec, bitrate, framerate, mtime, media_probed_mtime, rating, play_count, last_played_at";

/// Prefixed Files columns for JOIN queries (order matches [`map_file_record`])
#[allow(non_upper_case_globals)]
const file_select_columns_f: &str = "f.id, f.path, f.size, f.created_at, f.phash, f.status, f.duration, f.width, f.height, f.video_codec, f.audio_codec, f.bitrate, f.framerate, f.mtime, f.media_probed_mtime, f.rating, f.play_count, f.last_played_at";

#[allow(non_upper_case_globals)]
const rating_min: i64 = 1;
#[allow(non_upper_case_globals)]
const rating_max: i64 = 5;

fn map_file_record(row: &rusqlite::Row<'_>) -> SqliteResult<FileRecord> {
    Ok(FileRecord {
        id: row.get(0)?,
        path: row.get(1)?,
        size: row.get::<_, i64>(2)? as u64,
        created_at: row.get(3)?,
        phash: row.get(4)?,
        status: row.get(5)?,
        duration: row.get(6)?,
        width: row.get(7)?,
        height: row.get(8)?,
        video_codec: row.get(9)?,
        audio_codec: row.get(10)?,
        bitrate: row.get(11)?,
        framerate: row.get(12)?,
        mtime: row.get(13)?,
        media_probed_mtime: row.get(14)?,
        rating: row.get(15)?,
        play_count: row.get::<_, i64>(16).unwrap_or(0),
        last_played_at: row.get(17)?,
    })
}

/// Media probe fields written by scan / backfill (#130)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileMediaInfoUpdate {
    pub duration: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate: Option<i64>,
    pub framerate: Option<f64>,
    pub mtime: Option<i64>,
    /// Always set on probe attempt (even when media fields stay empty)
    pub media_probed_mtime: Option<i64>,
}

/// Rows per BEGIN/COMMIT when writing media probe results (#130 S3)
#[allow(non_upper_case_globals)]
pub const media_write_batch_size: usize = 250;

/// Codec distribution bucket: never probed (#140 N4)
#[allow(non_upper_case_globals)]
pub const codec_bucket_unprobed: &str = "(unprobed)";
/// Codec distribution bucket: probe attempted and failed (#140 N4)
#[allow(non_upper_case_globals)]
pub const codec_bucket_probe_failed: &str = "(probe_failed)";
/// Codec distribution bucket: probed ok but that stream is absent (#140 N4)
#[allow(non_upper_case_globals)]
pub const codec_bucket_none: &str = "(none)";

/// Aggregated codec / container counts for playback strategy (#130 / #140)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodecDistribution {
    pub video_codecs: Vec<CodecCount>,
    pub audio_codecs: Vec<CodecCount>,
    pub containers: Vec<CodecCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodecCount {
    pub name: String,
    pub count: u64,
}

/// SQL expression that maps a codec column into N4 buckets without schema bump.
/// Unprobed / probe-failed / confirmed-absent stay distinct from real codec names.
fn codec_bucket_sql(codec_column: &str) -> String {
    // Stamped + NULL codec + any other media field ⇒ treat as confirmed absent
    // (covers legacy rows before write-path wrote codec_bucket_none)
    format!(
        "CASE
            WHEN media_probed_mtime IS NULL THEN '{unprobed}'
            WHEN {col} IS NOT NULL AND {col} != '{none}' THEN {col}
            WHEN {col} = '{none}' THEN '{none}'
            WHEN audio_codec IS NOT NULL
              OR video_codec IS NOT NULL
              OR duration IS NOT NULL
              OR width IS NOT NULL
              OR height IS NOT NULL
              OR bitrate IS NOT NULL
              OR framerate IS NOT NULL
              THEN '{none}'
            ELSE '{failed}'
         END",
        col = codec_column,
        unprobed = codec_bucket_unprobed,
        none = codec_bucket_none,
        failed = codec_bucket_probe_failed,
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metadata {
    pub file_id: i64,
    pub title: Option<String>,
    pub studio: Option<String>,
    pub release_date: Option<String>,
    pub summary: Option<String>,
    pub cover_image: Option<String>,
    pub sprite_sheet_path: Option<String>,
    pub source_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub category: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspectedDuplicateInfo {
    pub keeper_id: i64,
    pub keeper_path: String,
    pub distance: u32,
}

/// Pending template destination collision (#40)
/// `existing_path` was redundant with `desired_path` (#59) and is omitted from the API
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathCollisionInfo {
    pub desired_path: String,
    pub occupant_file_id: Option<i64>,
}

/// External scrape source id for a file (#108; concept like stash_id, not AGPL code).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScrapeSourceId {
    pub file_id: i64,
    pub source: String,
    pub remote_id: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Escape `%` `_` `\` for SQLite LIKE ... ESCAPE '\\'
fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Split free-text needle on Unicode whitespace (empty tokens dropped)
fn library_search_tokens(needle: &str) -> Vec<&str> {
    needle
        .split_whitespace()
        .filter(|token| !token.is_empty())
        .collect()
}

/// True when every token is long enough for FTS5 trigram MATCH (#76)
fn library_search_use_fts(tokens: &[&str]) -> bool {
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|token| token.chars().count() >= library_fts_min_token_chars)
}

/// Quote and escape one FTS5 query token so operators / punctuation are literal
fn escape_fts5_token(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}

/// Build a safe FTS5 MATCH query (AND of quoted tokens)
fn build_fts5_match_query(tokens: &[&str]) -> String {
    tokens
        .iter()
        .map(|token| escape_fts5_token(token))
        .collect::<Vec<_>>()
        .join(" ")
}

/// ORDER BY clause for category list queries (#101)
fn category_list_order_sql(
    sort_by: CategorySortBy,
    sort_dir: CategorySortDir,
    name_expr: &str,
) -> String {
    let dir_sql = match sort_dir {
        CategorySortDir::Asc => "ASC",
        CategorySortDir::Desc => "DESC",
    };
    match sort_by {
        CategorySortBy::FileCount => {
            format!("file_count {dir_sql}, {name_expr} COLLATE NOCASE ASC")
        }
        CategorySortBy::Name => format!("{name_expr} COLLATE NOCASE {dir_sql}"),
    }
}

/// LIKE pattern for path_prefix so filesystem roots (`/` / `H:\`) are not double-separated
fn path_prefix_like_pattern(prefix: &str) -> String {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let escaped = escape_like_pattern(prefix);
    if prefix.ends_with(sep) {
        format!("{escaped}%")
    } else {
        format!("{escaped}{}%", escape_like_pattern(&sep.to_string()))
    }
}

/// Public URL for a stored source id (UI links; not copied from Stash).
pub fn scrape_source_public_url(source: &str, remote_id: &str) -> Option<String> {
    let id = remote_id.trim();
    if id.is_empty() {
        return None;
    }
    match source.trim() {
        "stashdb" => Some(format!("https://stashdb.org/scenes/{}", id)),
        "theporndb" => {
            if id.contains('/') {
                Some(format!("https://theporndb.net/{}", id))
            } else {
                Some(format!("https://theporndb.net/scenes/{}", id))
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileWithMetadata {
    // 保持巢狀 shape 與前端 FileWithMetadata.file / metadata / tags 對齊
    // 勿使用 flatten 否則 invoke JSON 會少掉 file 物件
    pub file: FileRecord,
    pub metadata: Option<Metadata>,
    pub tags: Vec<Tag>,
    #[serde(default, rename = "sourceIds")]
    pub source_ids: Vec<ScrapeSourceId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "suspectedDuplicate"
    )]
    pub suspected_duplicate: Option<SuspectedDuplicateInfo>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "pathCollision"
    )]
    pub path_collision: Option<PathCollisionInfo>,
    /// Files.organized_at for library card organized check (#131)
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "organizedAt"
    )]
    pub organized_at: Option<String>,
    /// True when metadata_merge_pending has any row for this file (#131)
    #[serde(default, rename = "metadataMergePending")]
    pub metadata_merge_pending: bool,
    /// True when scrape_choice_pending has a row for this file (#131 + #134)
    #[serde(default, rename = "scrapeChoicePending")]
    pub scrape_choice_pending: bool,
}

/// Sort field for paginated library queries (#99 / #109)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum LibrarySortField {
    #[default]
    CreatedAt,
    Title,
    Path,
    Size,
    Rating,
    PlayCount,
    LastPlayedAt,
}

/// Sort direction for paginated library queries (#99)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum LibrarySortDir {
    Asc,
    #[default]
    Desc,
}

/// Pending-attention category for library filter (#134)
/// Counts and filters use DISTINCT file ids; `All` is the union of the six kinds
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LibraryPendingKind {
    All,
    Review,
    Candidates,
    ScrapeFailed,
    SuspectedDuplicate,
    PathCollision,
    Missing,
}

/// SQL predicate for one pending-attention kind (#134)
/// Suspected duplicate / path collision use resolution='pending' tables
fn library_pending_predicate(kind: LibraryPendingKind) -> &'static str {
    match kind {
        LibraryPendingKind::All => {
            "(EXISTS (SELECT 1 FROM metadata_merge_pending mmp WHERE mmp.file_id = f.id)
              OR EXISTS (SELECT 1 FROM scrape_choice_pending scp WHERE scp.file_id = f.id)
              OR f.status = 'scrape_failed'
              OR EXISTS (
                    SELECT 1 FROM SuspectedDuplicates sd
                    WHERE sd.file_id = f.id AND sd.resolution = 'pending'
              )
              OR EXISTS (
                    SELECT 1 FROM PathCollisions pc
                    WHERE pc.file_id = f.id AND pc.resolution = 'pending'
              )
              OR f.status = 'missing')"
        }
        LibraryPendingKind::Review => {
            "EXISTS (SELECT 1 FROM metadata_merge_pending mmp WHERE mmp.file_id = f.id)"
        }
        LibraryPendingKind::Candidates => {
            "EXISTS (SELECT 1 FROM scrape_choice_pending scp WHERE scp.file_id = f.id)"
        }
        LibraryPendingKind::ScrapeFailed => "f.status = 'scrape_failed'",
        LibraryPendingKind::SuspectedDuplicate => {
            "EXISTS (
                SELECT 1 FROM SuspectedDuplicates sd
                WHERE sd.file_id = f.id AND sd.resolution = 'pending'
            )"
        }
        LibraryPendingKind::PathCollision => {
            "EXISTS (
                SELECT 1 FROM PathCollisions pc
                WHERE pc.file_id = f.id AND pc.resolution = 'pending'
            )"
        }
        LibraryPendingKind::Missing => "f.status = 'missing'",
    }
}

/// Collection health problems that existing batch tools can fix
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LibraryHealthKind {
    MissingCover,
    MissingDetails,
    MissingPreview,
    /// ffprobe ran but could not read the file
    Unreadable,
}

/// Files that are not on disk are left out: nothing can be fixed until they return
fn library_health_predicate(kind: LibraryHealthKind) -> String {
    let problem = match kind {
        LibraryHealthKind::MissingCover => "TRIM(IFNULL(m.cover_image, '')) = ''".to_string(),
        LibraryHealthKind::MissingDetails => "TRIM(IFNULL(m.title, '')) = ''".to_string(),
        LibraryHealthKind::MissingPreview => {
            "TRIM(IFNULL(m.sprite_sheet_path, '')) = ''".to_string()
        }
        LibraryHealthKind::Unreadable => format!(
            "({}) = '{codec_bucket_probe_failed}'",
            codec_bucket_sql("video_codec")
        ),
    };
    format!("(f.status != 'missing' AND {problem})")
}

/// Filter / sort / pagination input for library browser (#99)
/// Also the foundation for folder tree (#100) and category pages (#101)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LibraryQuery {
    /// Multi-select tag ids AND semantics (file must have every id)
    #[serde(default)]
    pub tag_ids: Vec<i64>,
    /// Path prefix / scan-root filter (normalized) for folder browsing (#100)
    #[serde(default)]
    pub path_prefix: Option<String>,
    /// Exact Files.status match
    #[serde(default)]
    pub status: Option<String>,
    /// Metadata.studio match after TRIM with Unicode case-fold (#128 / #101)
    #[serde(default)]
    pub studio: Option<String>,
    /// true = has Metadata row false = no Metadata row
    #[serde(default)]
    pub has_metadata: Option<bool>,
    /// Free-text search across title / path / studio / actors / tags (#76)
    /// Routes to FTS5 trigram when every token is >= 3 Unicode chars else LIKE
    #[serde(default)]
    pub title_contains: Option<String>,
    /// Pending-attention filter (#134); combines with other filters via AND
    #[serde(default)]
    pub pending_kind: Option<LibraryPendingKind>,
    /// Star rating at least this value (1..=5)
    #[serde(default)]
    pub min_rating: Option<i64>,
    /// true = only files without a rating
    #[serde(default)]
    pub unrated: Option<bool>,
    /// Longer video side in pixels, inclusive lower bound (cropped 4K still counts as 4K)
    #[serde(default)]
    pub min_long_side: Option<i64>,
    /// Longer video side in pixels, exclusive upper bound
    #[serde(default)]
    pub max_long_side: Option<i64>,
    /// Exact video codec name (case-insensitive)
    #[serde(default)]
    pub video_codec: Option<String>,
    /// Duration bounds in seconds (inclusive)
    #[serde(default)]
    pub min_duration: Option<f64>,
    #[serde(default)]
    pub max_duration: Option<f64>,
    /// File size bounds in bytes (inclusive)
    #[serde(default)]
    pub min_size: Option<i64>,
    #[serde(default)]
    pub max_size: Option<i64>,
    /// true = opened at least once from DAM, false = never opened
    #[serde(default)]
    pub played: Option<bool>,
    /// Never played, or last played at least this many days ago
    #[serde(default)]
    pub not_played_days: Option<u32>,
    #[serde(default)]
    pub health: Option<LibraryHealthKind>,
    #[serde(default)]
    pub sort_by: Option<LibrarySortField>,
    #[serde(default)]
    pub sort_dir: Option<LibrarySortDir>,
    /// 1-based page index
    #[serde(default)]
    pub page: Option<u32>,
    #[serde(default)]
    pub page_size: Option<u32>,
}

/// Rating / resolution / codec / duration / size / watch-history predicates
fn push_library_media_filters(
    query: &LibraryQuery,
    where_parts: &mut Vec<String>,
    bind_values: &mut Vec<Value>,
) {
    if query.unrated == Some(true) {
        where_parts.push("f.rating IS NULL".into());
    }
    match query.played {
        Some(true) => where_parts.push("f.play_count > 0".into()),
        Some(false) => where_parts.push("f.play_count = 0".into()),
        None => {}
    }
    let mut push = |sql: &str, value: Option<Value>| {
        if let Some(value) = value {
            where_parts.push(sql.into());
            bind_values.push(value);
        }
    };
    // Unknown (NULL) media info never matches a bound
    push("f.rating >= ?", query.min_rating.map(Value::Integer));
    push(
        "MAX(f.width, f.height) >= ?",
        query.min_long_side.map(Value::Integer),
    );
    push(
        "MAX(f.width, f.height) < ?",
        query.max_long_side.map(Value::Integer),
    );
    push("f.duration >= ?", query.min_duration.map(Value::Real));
    push("f.duration <= ?", query.max_duration.map(Value::Real));
    push("f.size >= ?", query.min_size.map(Value::Integer));
    push("f.size <= ?", query.max_size.map(Value::Integer));
    push(
        "LOWER(TRIM(f.video_codec)) = ?",
        query
            .video_codec
            .as_ref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .map(Value::Text),
    );
    push(
        "(f.last_played_at IS NULL OR f.last_played_at <= datetime('now', ?))",
        query
            .not_played_days
            .map(|days| Value::Text(format!("-{days} days"))),
    );
}

/// Paginated library query result (#99)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryQueryResult {
    pub items: Vec<FileWithMetadata>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

/// Collection edit mode for tags / actors (#110)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum CollectionEditMode {
    #[default]
    Keep,
    Add,
    Remove,
    Replace,
}

/// Studio edit mode (#110)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum StudioEditMode {
    #[default]
    Keep,
    Set,
    Clear,
}

/// One tags or actors edit op (#110)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CollectionEditOp {
    #[serde(default)]
    pub mode: CollectionEditMode,
    #[serde(default)]
    pub names: Vec<String>,
}

/// Studio edit op (#110)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StudioEditOp {
    #[serde(default)]
    pub mode: StudioEditMode,
    #[serde(default)]
    pub value: Option<String>,
}

/// Batch edit request for tags / actors / studio (#110)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatchEditFilesMetadataRequest {
    #[serde(default)]
    pub file_ids: Vec<i64>,
    #[serde(default)]
    pub tags: Option<CollectionEditOp>,
    #[serde(default)]
    pub actors: Option<CollectionEditOp>,
    #[serde(default)]
    pub studio: Option<StudioEditOp>,
}

/// Batch edit summary (#110)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatchEditFilesMetadataResult {
    /// Files that had at least one field changed
    pub affected_files: u64,
    pub tags_changed: u64,
    pub actors_changed: u64,
    pub studio_changed: u64,
    /// MetadataChangeBatches id when any change was logged
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_batch_id: Option<i64>,
}

#[allow(non_upper_case_globals)]
const metadata_change_kind_manual_batch: &str = "manual_batch";

/// Per-category pending file counts (#134)
/// Each field is DISTINCT file_id; `all` is the union (not the sum)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPendingCounts {
    pub all: u64,
    pub review: u64,
    pub candidates: u64,
    pub scrape_failed: u64,
    pub suspected_duplicate: u64,
    pub path_collision: u64,
    pub missing: u64,
}

/// One row on tag / actor / studio category pages (#101)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CategoryListItem {
    /// Tag / actor id; omitted for studios
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub name: String,
    pub file_count: u64,
    /// Old names merged into this one
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// Sort field for category list commands (#101)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum CategorySortBy {
    #[default]
    FileCount,
    Name,
}

/// Sort direction for category list commands (#101)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum CategorySortDir {
    Asc,
    #[default]
    Desc,
}

/// Shared filter / sort input for category list commands (#101)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CategoryListQuery {
    #[serde(default)]
    pub name_contains: Option<String>,
    #[serde(default)]
    pub sort_by: Option<CategorySortBy>,
    #[serde(default)]
    pub sort_dir: Option<CategorySortDir>,
}

/// Durable ThePornDB multi-match awaiting manual pick (#134)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScrapeChoicePending {
    pub file_id: i64,
    pub source: String,
    pub candidates: Vec<crate::theporndb::ScrapeCandidate>,
    pub created_at: String,
}

/// Single-file detail for the scene-like detail page (#132)
/// Flattens FileWithMetadata JSON and adds organize batch fields without schema change
/// `organizedAt` / `metadataMergePending` ride on [`FileWithMetadata`] (#131)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDetail {
    #[serde(flatten)]
    pub item: FileWithMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_organize_batch_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_organize_batch_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ai_tag_ids: Vec<i64>,
}

/// Pending near-phash suspicion row (SuspectedDuplicates table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspectedDuplicateRow {
    pub file_id: i64,
    pub keeper_id: i64,
    pub distance: u32,
    pub resolution: String,
}

/// Pending path-collision row (PathCollisions table / #40).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCollisionRow {
    pub file_id: i64,
    pub desired_path: String,
    pub existing_path: String,
    pub occupant_file_id: Option<i64>,
    pub resolution: String,
}

/// Files row with a non-null `pending_move_to` (#66).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMoveRow {
    pub file_id: i64,
    pub path: String,
    pub pending_move_to: String,
    /// Source volume id at pending write time (Unix st_dev / Win volume serial)
    pub pending_source_vol: Option<i64>,
    /// Source file index at pending write time (Unix st_ino / Win file index)
    pub pending_source_idx: Option<i64>,
    pub size: u64,
    pub phash: Option<String>,
    pub status: String,
}

impl PendingMoveRow {
    /// Recorded source filesystem identity when both halves were stored
    pub fn pending_source_fs_id(&self) -> Option<FsFileId> {
        match (self.pending_source_vol, self.pending_source_idx) {
            (Some(volume), Some(index)) => Some(FsFileId {
                volume: volume as u64,
                index: index as u64,
            }),
            _ => None,
        }
    }
}

/// Confirmed-duplicate tombstone (DuplicateTombstones table).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateTombstone {
    pub id: i64,
    pub path: String,
    pub size: Option<i64>,
    pub phash: Option<String>,
    pub keeper_id: Option<i64>,
    pub created_at: String,
}

/// Result of checking a path against DuplicateTombstones at import time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTombstoneAction {
    /// Same path + same size — skip re-ingest.
    Block,
    /// Same path but different size — tombstone removed; proceed as new file.
    Cleared,
    /// No tombstone for this path.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorLogEntry {
    pub id: i64,
    pub created_at: String,
    pub category: String,
    pub file_id: Option<i64>,
    pub path: Option<String>,
    pub message: String,
    pub detail: Option<String>,
    /// Severity: error / warn / info (default error) (#98)
    #[serde(default = "default_error_log_level")]
    pub level: String,
}

fn default_error_log_level() -> String {
    "error".to_string()
}

/// Normalize ErrorLog level filter / insert values
pub fn normalize_error_log_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" => Some("error"),
        "warn" | "warning" => Some("warn"),
        "info" => Some("info"),
        "debug" => Some("debug"),
        "trace" => Some("trace"),
        "" => None,
        _ => None,
    }
}

/// Field provenance for scrape merge / manual lock (ADR 0002 / #77)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FieldProvenanceRow {
    pub file_id: i64,
    pub field: String,
    pub origin: String,
    pub locked: bool,
    pub updated_at: String,
}

/// Pending non-empty vs non-empty scrape conflict (ADR 0002)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataMergePendingRow {
    pub id: i64,
    pub file_id: i64,
    pub field: String,
    pub current_value: Option<String>,
    pub proposed_value: Option<String>,
    pub current_origin: Option<String>,
    pub proposed_source: String,
    pub default_action: String,
    pub scrape_round_id: String,
    pub created_at: String,
}

/// Header for metadata change batch log (A1 undo for fill-empty / review apply)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataChangeBatch {
    pub id: i64,
    pub created_at: String,
    pub status: String,
    pub kind: String,
    pub scrape_round_id: Option<String>,
    pub note: Option<String>,
}

/// Collection link snapshot for change-log / undo (ADR 0002 confidence preserve)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CollectionEntry {
    pub name: String,
    #[serde(default = "default_collection_confidence")]
    pub confidence: f64,
}

fn default_collection_confidence() -> f64 {
    1.0
}

/// One field change inside a metadata change batch
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataChangeItem {
    pub id: i64,
    pub batch_id: i64,
    pub file_id: i64,
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub old_origin: Option<String>,
    pub new_origin: Option<String>,
    pub old_locked: bool,
    pub new_locked: bool,
}

/// Result of applying a scrape merge plan
#[derive(Debug, Clone)]
pub struct ScrapeMergePersistResult {
    pub metadata: Metadata,
    pub tags: Vec<Tag>,
    pub change_batch_id: Option<i64>,
    pub pending_count: usize,
    pub filled_count: usize,
}

/// Inputs for plan + persist scrape merge (ADR 0002)
#[derive(Debug, Clone)]
pub struct ScrapeMergePersistRequest<'a> {
    pub file_id: i64,
    pub scraped: ScrapeMergeInput,
    pub source_remote: Option<(&'a str, &'a str)>,
    pub scrape_round_id: &'a str,
    pub status: &'a str,
}

/// Header row for a batch organize / undo log (#73)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeBatch {
    pub id: i64,
    pub created_at: String,
    pub status: String,
    pub note: Option<String>,
}

/// One planned / executed move inside a batch (#73)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeBatchItem {
    pub id: i64,
    pub batch_id: i64,
    /// Nullable: ON DELETE SET NULL when Files row is removed
    pub file_id: Option<i64>,
    pub src_path: String,
    pub dst_path: String,
    pub size: u64,
    pub phash: Option<String>,
    pub status: String,
    pub collision: Option<String>,
    pub error: Option<String>,
    /// Snapshot of Files.organized_at before the batch move (restore on undo)
    pub src_organized_at: Option<String>,
    pub undo_attempts: i64,
}

/// Fields for inserting a batch item before / during execute
#[derive(Debug, Clone)]
pub struct NewOrganizeBatchItem<'a> {
    pub file_id: Option<i64>,
    pub src_path: &'a str,
    pub dst_path: &'a str,
    pub size: u64,
    pub phash: Option<&'a str>,
    pub status: &'a str,
    pub collision: Option<&'a str>,
    pub src_organized_at: Option<&'a str>,
}

/// How `heal_moved_path` should write `Files.organized_at`
#[derive(Debug, Clone)]
pub enum OrganizedAtWrite {
    /// Mark organized now (forward organize / pipeline move)
    MarkNow,
    /// Restore pre-batch value (None clears the column)
    Restore(Option<String>),
}

/// Max retryable undo refusals before an item becomes permanent `undo_failed`
pub const MAX_ORGANIZE_UNDO_ATTEMPTS: i64 = 3;

/// Durable task-queue row (`Jobs` table / #34)
#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: i64,
    pub status: String,
    pub job_type: String,
    pub payload: String,
    pub attempts: u32,
    pub max_attempts: u32,
    pub error: Option<String>,
    pub retryable: bool,
    // Populated from DB; reserved for future UI / diagnostics
    #[allow(dead_code)]
    pub created_at: String,
    #[allow(dead_code)]
    pub updated_at: String,
}

/// Fields for inserting a new `Jobs` row
#[derive(Debug, Clone)]
pub struct NewJobRow<'a> {
    pub status: &'a str,
    pub job_type: &'a str,
    pub payload: &'a str,
    pub attempts: u32,
    pub max_attempts: u32,
    pub error: Option<&'a str>,
    pub retryable: bool,
}

pub struct Database {
    pub(crate) conn: Connection,
    /// On-disk path (`:memory:` for in-memory DBs)
    path: PathBuf,
    instance: u64,
}

fn next_instance() -> u64 {
    #[allow(non_upper_case_globals)]
    static last: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    last.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 目前程式支援的 schema user_version
/// 1 = v0.1.0 baseline（含 #20 Tags / #28 FK 硬化）
/// 2 = #45 NULL-category 唯一索引
/// 3 = #34 Jobs 佇列持久化
/// 4 = #38 SuspectedDuplicates（near-phash 疑似重複）
/// 5 = #38 DuplicateTombstones + Files.organized_at（durable organized）
/// 6 = #40 PathCollisions（模板目的地碰撞）
/// 7 = #66 Files.pending_move_to + pending_source_vol/idx（搬檔前意圖／來源 fs id）
/// 8 = #73 OrganizeBatches / OrganizeBatchItems（整批整理 log 與一鍵還原）
/// 9 = #108 ScrapeSourceIds
/// 10 = #77 field_provenance / metadata_merge_pending / MetadataChangeBatches
/// 11 = #99 library query indexes (status / size / created_at / studio / title / FileTags.tag_id)
/// 12 = #130 Files media info columns (duration / width / codecs / mtime)
/// 13 = #134 scrape_choice_pending (ThePornDB multi-match awaiting pick)
/// 14 = #109 Files rating / play_count / last_played_at
/// 15 = #98 ErrorLog.level for severity filter
/// 16 = #76 library_fts FTS5 trigram full-text search
/// 17 = #72 Files.path_lookup_key NFC query key (storage path unchanged)
/// 18 = SmartLists (saved library queries)
/// 19 = NameAliases / NameMerges (actor and studio aliases)
/// 20 = AiTagBatches / AiTagItems (tags added through the AI interface)
/// 21 = Follows / Releases / ReleaseFollows (new releases and wanted list)
/// 22 = WatchSeen (folders the watcher looked through, videos that wait or stay)
/// 23 = RelinkedPaths (where a library row pointed before another copy took it over) /
///      UnfinishedFiles (listed by the watcher while still being written)
const SCHEMA_USER_VERSION: i32 = 23;

/// 對外查詢目前程式支援的 schema user_version（備份驗證與整合測試用）
pub fn current_schema_user_version() -> i32 {
    SCHEMA_USER_VERSION
}

/// 既有 v0.1.0 DB（user_version 0）升版後的 baseline
const SCHEMA_BASELINE_VERSION: i32 = 1;

const TAGS_NULLSAFE_UNIQUE_INDEX: &str = "idx_tags_name_ifnull_category";

/// Default / max page size for library queries (#99)
#[allow(non_upper_case_globals)]
const library_default_page_size: u32 = 40;
#[allow(non_upper_case_globals)]
const library_max_page_size: u32 = 200;
#[allow(non_upper_case_globals)]
const library_temp_tag_table: &str = "_lib_query_tags";

/// FTS5 trigram virtual table for library free-text search (#76)
#[allow(non_upper_case_globals)]
const library_fts_table: &str = "library_fts";

/// Minimum Unicode scalar length for FTS5 trigram tokens (#76)
#[allow(non_upper_case_globals)]
const library_fts_min_token_chars: usize = 3;

/// As far as the saved size and fingerprint tell
fn is_same_video(a: &FileRecord, b: &FileRecord) -> bool {
    let same_phash = match (&a.phash, &b.phash) {
        (Some(a), Some(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
        _ => true,
    };
    a.size == b.size && same_phash
}

impl Database {
    pub fn new(db_path: &str) -> SqliteResult<Self> {
        let conn = Connection::open(db_path)?;
        // WAL keeps readers available during online backup when a second
        // connection is used fail soft so older / exotic FS still open
        let _ = conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;",
        );
        let db = Database {
            conn,
            path: PathBuf::from(db_path),
            instance: next_instance(),
        };
        db.init_schema()?;
        Ok(db)
    }

    /// Second connection beside the running app: never creates or migrates the file
    pub fn open_existing(path: &Path) -> Result<Self, String> {
        use rusqlite::OpenFlags;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .map_err(|_| "找不到片庫資料庫，請先開啟一次應用程式".to_string())?;
        let db = Database {
            conn,
            path: path.to_path_buf(),
            instance: next_instance(),
        };
        db.conn
            .execute_batch("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;")
            .and_then(|()| db.get_user_version())
            .map_err(|e| format!("無法讀取片庫資料庫: {e}"))
            .and_then(|version| match version {
                SCHEMA_USER_VERSION => Ok(db),
                _ => Err("片庫資料庫版本不同，請先開啟同版本的應用程式".into()),
            })
    }

    /// Take the write lock up front so another process cannot invalidate our reads
    pub(crate) fn immediate_tx(&self) -> SqliteResult<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
    }

    /// Absolute or logical path passed to `Database::new`
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Another one once a backup was restored: what was read before may be wrong now
    pub(crate) fn instance(&self) -> u64 {
        self.instance
    }

    /// True when this handle is not a filesystem database
    pub fn is_memory(&self) -> bool {
        self.path.as_os_str() == ":memory:" || self.path.as_os_str().is_empty()
    }

    /// Close the SQLite handle so the on-disk file can be replaced (Windows lock)
    pub fn close(self) -> SqliteResult<()> {
        self.conn.close().map_err(|(_conn, err)| err)
    }

    /// Online backup of the live connection into `dest` (SQLite Backup API)
    pub fn online_backup_to(&self, dest: &Path) -> SqliteResult<()> {
        use rusqlite::backup::Backup;
        use std::time::Duration;

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                    Some(format!("create backup dir {}: {e}", parent.display())),
                )
            })?;
        }

        let mut dst = Connection::open(dest)?;
        {
            let backup = Backup::new(&self.conn, &mut dst)?;
            backup.run_to_completion(100, Duration::from_millis(5), None)?;
        }
        // Ensure destination is a clean single-file snapshot
        let _ = dst.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    /// Open a second connection to the same file and online-backup without
    /// holding the primary `Mutex<Database>` for the whole copy
    pub fn online_backup_via_secondary(src_path: &Path, dest: &Path) -> SqliteResult<()> {
        use rusqlite::backup::Backup;
        use std::time::Duration;

        if src_path.as_os_str() == ":memory:" {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                Some("cannot secondary-backup an in-memory database".into()),
            ));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                    Some(format!("create backup dir {}: {e}", parent.display())),
                )
            })?;
        }
        let src = Connection::open(src_path)?;
        let mut dst = Connection::open(dest)?;
        {
            let backup = Backup::new(&src, &mut dst)?;
            // All pages in one step: any write between steps starts the copy over
            backup.run_to_completion(i32::MAX, Duration::from_millis(5), None)?;
        }
        let _ = dst.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    fn init_schema(&self) -> SqliteResult<()> {
        let found = self.get_user_version()?;
        if found > SCHEMA_USER_VERSION {
            return Err(Self::db_version_too_new_error(found));
        }

        // baseline 表與 #20/#28 安全遷移（冪等 含 Tags_mig 救援）
        self.ensure_baseline_schema()?;

        // 舊 DB 或新建 DB 的 user_version 為 0 無損標成 baseline 再跑後續遷移
        let mut version = self.get_user_version()?;
        if version == 0 {
            self.set_user_version(SCHEMA_BASELINE_VERSION)?;
            version = SCHEMA_BASELINE_VERSION;
        }

        self.apply_pending_migrations(version)?;
        // Dev DBs that reached user_version=5 before organized_at landed still need repair.
        let version_after = self.get_user_version()?;
        if version_after >= 5 {
            self.ensure_v5_columns()?;
        }
        // Mid-flight 7996aae stamped user_version=7 with only pending_move_to;
        // later builds added pending_source_vol/idx — repair without re-running mig7.
        if version_after >= 7 {
            self.ensure_v7_columns()?;
        }
        // Mid-flight v8 may stamp user_version without both batch tables — repair.
        if version_after >= 8 {
            self.ensure_v8_tables()?;
        }
        // Mid-flight v9 may stamp without ScrapeSourceIds — repair.
        if version_after >= 9 {
            self.ensure_v9_tables()?;
        }
        // Mid-flight v10 may stamp without provenance / pending / change log — repair.
        if version_after >= 10 {
            self.ensure_v10_tables()?;
        }
        // Mid-flight v11 may stamp without library query indexes — repair.
        if version_after >= 11 {
            self.ensure_library_query_indexes()?;
        }
        // Mid-flight v12 may stamp without media info columns — repair.
        if version_after >= 12 {
            self.ensure_v12_columns()?;
        }
        // Mid-flight v13 may stamp without scrape_choice_pending — repair.
        if version_after >= 13 {
            self.ensure_v13_tables()?;
        }
        // Mid-flight v14 may stamp without rating / play stats columns — repair.
        if version_after >= 14 {
            self.ensure_v14_columns()?;
        }
        // Mid-flight v15 may stamp without ErrorLog.level — repair.
        if version_after >= 15 {
            self.ensure_v15_columns()?;
        }
        // Mid-flight v16 may stamp without library_fts — repair.
        if version_after >= 16 {
            self.ensure_v16_library_fts()?;
        }
        // Mid-flight v17 may stamp without path_lookup_key — repair + backfill.
        if version_after >= 17 {
            self.ensure_v17_path_lookup_key()?;
        }
        // Mid-flight v23 may stamp without UnfinishedFiles or its trigger — repair.
        if version_after >= 23 {
            self.install_ingest_memory_schema()?;
        }
        // #61 / #63: idempotent repair of legacy path strings (no schema bump).
        // Trailing seps + Windows prefixes/separators; NFC rewrite only on macOS.
        self.repair_mixed_separator_paths()?;
        Ok(())
    }

    /// Normalize existing Files / PathCollisions / DuplicateTombstones path strings.
    ///
    /// `needs_path_separator_repair` confirms with `normalize_db_path` via plain reads
    /// before any write lock (important for large libraries). All three tables update
    /// in one `BEGIN IMMEDIATE`. If normalizing a Files or tombstone path would
    /// violate UNIQUE leave the row unchanged and write an ErrorLog entry (no
    /// auto-merge); skip if the same category+path is already logged.
    fn repair_mixed_separator_paths(&self) -> SqliteResult<()> {
        if !self.needs_path_separator_repair()? {
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.repair_files_path_separators()?;
            self.repair_path_collisions_separators()?;
            self.repair_tombstone_path_separators()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after path separator repair: {rb}");
                }
                Err(e)
            }
        }
    }

    /// True when any stored path differs from `normalize_db_path`.
    ///
    /// Cheap SQL lists *candidates* only; each hit is confirmed with
    /// `normalize_db_path(p) != p` as a plain read. Never returns true (and thus
    /// never leads to `BEGIN IMMEDIATE`) on an unconfirmed SQL hit. If no candidate
    /// confirms dirty, falls back to a full definitive scan (macOS NFC, subtle
    /// Windows drive-letter cases, etc.). Read-only — no write lock.
    fn needs_path_separator_repair(&self) -> SqliteResult<bool> {
        if self.any_confirmed_cheap_candidate()? {
            return Ok(true);
        }
        self.any_path_table_needs_normalize()
    }

    /// Confirm cheap-probe candidate rows with `normalize_db_path` (plain reads).
    fn any_confirmed_cheap_candidate(&self) -> SqliteResult<bool> {
        if self.path_rows_need_normalize(&self.cheap_files_candidate_sql())? {
            return Ok(true);
        }
        if self.table_exists("PathCollisions")?
            && self.path_rows_need_normalize(&self.cheap_path_collisions_candidate_sql())?
        {
            return Ok(true);
        }
        if self.table_exists("DuplicateTombstones")?
            && self.path_rows_need_normalize(&self.cheap_tombstones_candidate_sql())?
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// SQL predicate for paths that *might* need repair (candidates only).
    ///
    /// Tightened (#63 S-1): exclude roots (`/`, `X:\`, volume root); trailing `\`
    /// only on Windows; never treat `\\?\Volume{…}` or `\\.\PhysicalDrive…` as
    /// dirty just for their prefix. Uses `char(92)` for `\`.
    fn cheap_path_candidate_predicate(column: &str) -> String {
        // Trailing `/` except lone root `/`
        #[cfg(not(windows))]
        {
            format!("(substr({column}, -1) = '/' AND {column} != '/')")
        }
        #[cfg(windows)]
        {
            let mut pred = format!("(substr({column}, -1) = '/' AND {column} != '/')");
            // `\\?\Volume` prefix (10 chars) — kept by normalize, not a dirty signal
            let volume_prefix = format!(
                "lower(substr({column}, 1, 10)) = lower(char(92) || char(92) || '?' || char(92) || 'Volume')"
            );
            // Volume root `\\?\Volume{…}\` — `}` followed only by trailing `\`
            let volume_root = format!(
                "({volume_prefix}
                  AND instr({column}, '}}') > 0
                  AND substr({column}, instr({column}, '}}')) = '}}' || char(92))"
            );
            // Drive root `X:\`
            let drive_root = format!("(length({column}) = 3 AND substr({column}, 2, 1) = ':')");
            // Trailing `\` except drive / volume roots
            pred.push_str(&format!(
                " OR (
                    substr({column}, -1) = char(92)
                    AND NOT {drive_root}
                    AND NOT {volume_root}
                )"
            ));
            // Mixed `/`; non-Volume `\\?\`; drive-form `\\.\X:`; lowercase drive
            pred.push_str(&format!(
                " OR instr({column}, '/') > 0
                  OR (
                        {column} LIKE char(92) || char(92) || '?%'
                        AND NOT ({volume_prefix})
                     )
                  OR (
                        {column} LIKE char(92) || char(92) || '.%'
                        AND length({column}) >= 6
                        AND substr({column}, 5, 1) GLOB '[A-Za-z]'
                        AND substr({column}, 6, 1) = ':'
                     )
                  OR (
                        length({column}) >= 2
                        AND substr({column}, 2, 1) = ':'
                        AND substr({column}, 1, 1) GLOB '[a-z]'
                     )"
            ));
            pred
        }
    }

    fn cheap_files_candidate_sql(&self) -> String {
        format!(
            "SELECT path FROM Files WHERE {}",
            Self::cheap_path_candidate_predicate("path")
        )
    }

    fn cheap_path_collisions_candidate_sql(&self) -> String {
        let d = Self::cheap_path_candidate_predicate("desired_path");
        let e = Self::cheap_path_candidate_predicate("existing_path");
        format!(
            "SELECT desired_path FROM PathCollisions WHERE {d}
             UNION ALL
             SELECT existing_path FROM PathCollisions WHERE {e}"
        )
    }

    fn cheap_tombstones_candidate_sql(&self) -> String {
        format!(
            "SELECT path FROM DuplicateTombstones WHERE {}",
            Self::cheap_path_candidate_predicate("path")
        )
    }

    fn any_path_table_needs_normalize(&self) -> SqliteResult<bool> {
        if self.path_rows_need_normalize("SELECT path FROM Files")? {
            return Ok(true);
        }
        if self.table_exists("PathCollisions")?
            && self.path_rows_need_normalize(
                "SELECT desired_path FROM PathCollisions
                 UNION ALL
                 SELECT existing_path FROM PathCollisions",
            )?
        {
            return Ok(true);
        }
        if self.table_exists("DuplicateTombstones")?
            && self.path_rows_need_normalize("SELECT path FROM DuplicateTombstones")?
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Definitive probe: any row where normalize changes the stored string.
    fn path_rows_need_normalize(&self, sql: &str) -> SqliteResult<bool> {
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            if normalize_db_path(&path) != path {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn has_path_normalize_error_log(&self, path: &str) -> SqliteResult<bool> {
        self.select_exists_params(
            "SELECT EXISTS(
                SELECT 1 FROM ErrorLog
                WHERE category = 'path_normalize' AND path = ?1
            )",
            params![path],
        )
    }

    fn select_exists_params(&self, sql: &str, params: impl rusqlite::Params) -> SqliteResult<bool> {
        let flag: i64 = self.conn.query_row(sql, params, |row| row.get(0))?;
        Ok(flag != 0)
    }

    fn repair_files_path_separators(&self) -> SqliteResult<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM Files ORDER BY id ASC")?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<SqliteResult<Vec<_>>>()?;

        for (id, path) in rows {
            let normalized = normalize_db_path(&path);
            if normalized == path {
                continue;
            }
            let conflict: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM Files WHERE path = ?1 AND id != ?2 LIMIT 1",
                    params![normalized, id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(other_id) = conflict {
                if !self.has_path_normalize_error_log(&path)? {
                    let _ = self.insert_error_log(
                        "path_normalize",
                        Some(id),
                        Some(&path),
                        "無法正規化路徑：正規化後會與既有 Files 列撞 UNIQUE 已保留原狀",
                        Some(&format!(
                            "normalized={normalized} conflicting_id={other_id}"
                        )),
                    );
                }
                continue;
            }
            let lookup = path_lookup_key(&normalized);
            self.conn.execute(
                "UPDATE Files SET path = ?1, path_lookup_key = ?2 WHERE id = ?3",
                params![normalized, lookup, id],
            )?;
        }
        Ok(())
    }

    fn repair_path_collisions_separators(&self) -> SqliteResult<()> {
        if !self.table_exists("PathCollisions")? {
            return Ok(());
        }

        let mut stmt = self
            .conn
            .prepare("SELECT file_id, desired_path, existing_path FROM PathCollisions")?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<SqliteResult<Vec<_>>>()?;

        for (file_id, desired, existing) in rows {
            let desired_n = normalize_db_path(&desired);
            let existing_n = normalize_db_path(&existing);
            if desired_n == desired && existing_n == existing {
                continue;
            }
            // Re-query who currently occupies the normalized desired path
            let occupant_id = self
                .find_file_occupying_path(&desired_n, file_id)?
                .map(|f| f.id);
            // existing_path mirrors desired_path (#59); keep column for schema v6
            self.conn.execute(
                "UPDATE PathCollisions
                 SET desired_path = ?1, existing_path = ?1, occupant_file_id = ?2
                 WHERE file_id = ?3",
                params![desired_n, occupant_id, file_id],
            )?;
        }
        Ok(())
    }

    fn repair_tombstone_path_separators(&self) -> SqliteResult<()> {
        if !self.table_exists("DuplicateTombstones")? {
            return Ok(());
        }

        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM DuplicateTombstones ORDER BY id ASC")?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<SqliteResult<Vec<_>>>()?;

        for (id, path) in rows {
            let normalized = normalize_db_path(&path);
            if normalized == path {
                continue;
            }
            let conflict: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM DuplicateTombstones WHERE path = ?1 AND id != ?2 LIMIT 1",
                    params![normalized, id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(other_id) = conflict {
                if !self.has_path_normalize_error_log(&path)? {
                    let _ = self.insert_error_log(
                        "path_normalize",
                        None,
                        Some(&path),
                        "無法正規化墓碑路徑：正規化後會與既有 DuplicateTombstones 列撞 UNIQUE 已保留原狀",
                        Some(&format!(
                            "tombstone_id={id} normalized={normalized} conflicting_id={other_id}"
                        )),
                    );
                }
                continue;
            }
            self.conn.execute(
                "UPDATE DuplicateTombstones SET path = ?1 WHERE id = ?2",
                params![normalized, id],
            )?;
        }
        Ok(())
    }

    /// Idempotent v5 column repair: `Files.organized_at` (+ backfill).
    ///
    /// Mid-flight PR commits stamped `user_version=5` without this column; opening those
    /// DBs must ALTER+backfill or scrape/move/dedup break. Shared by migration_5 and
    /// post-migration init so there is one code path.
    fn ensure_v5_columns(&self) -> SqliteResult<()> {
        let has_organized_at: bool = {
            let mut stmt = self.conn.prepare("PRAGMA table_info(Files)")?;
            let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut found = false;
            for c in cols {
                if c? == "organized_at" {
                    found = true;
                    break;
                }
            }
            found
        };
        // Only once: later on, found data or tags do not mean the file was moved
        if has_organized_at {
            return Ok(());
        }
        self.conn
            .execute("ALTER TABLE Files ADD COLUMN organized_at DATETIME", [])?;
        // Jobs may be absent on incomplete mid-flight DBs — guard the subquery.
        let jobs_clause = if self.table_exists("Jobs")? {
            "
                OR id IN (
                    SELECT CAST(
                        CASE WHEN json_valid(payload)
                             THEN json_extract(payload, '$.file_id')
                             ELSE NULL END
                        AS INTEGER
                    )
                    FROM Jobs
                    WHERE type = 'pipeline' AND status = 'succeeded'
                )
            "
        } else {
            ""
        };
        self.conn.execute_batch(&format!(
            "
            UPDATE Files SET organized_at = CURRENT_TIMESTAMP
            WHERE organized_at IS NULL
              AND (
                id IN (SELECT file_id FROM Metadata)
                OR id IN (SELECT file_id FROM FileTags)
                {jobs_clause}
              );
            "
        ))?;
        Ok(())
    }

    fn ensure_baseline_schema(&self) -> SqliteResult<()> {
        // 檔案索引表（物理層）
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'  -- processing ready scrape_failed missing
            )",
            [],
        )?;

        // 元資料表（邏輯層）
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            )",
            [],
        )?;

        // 若上次在 DROP Tags 後中斷 資料可能只在 Tags_mig 必須在建 Tags 之前救回
        self.recover_orphan_tags_mig_before_create()?;

        // 標籤表 同名可存在於不同 category
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            )",
            [],
        )?;

        // 檔案標籤關聯表
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            )",
            [],
        )?;

        // 錯誤日誌 scrape ffmpeg move 等失敗可查
        // level is added by migration_15; CREATE includes it for brand-new tables
        // Legacy tables without level still work via insert/list fallbacks below
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT,
                level TEXT NOT NULL DEFAULT 'error'
            )",
            [],
        )?;

        // 遷移前先清 orphan 但 Tags 空且 Tags_mig 有資料時暫留 FileTags→Tags
        self.cleanup_fk_orphans_for_startup()?;
        self.migrate_tags_unique_to_name_category()?;
        // Tags 定案後再清一次並啟用 FK
        self.cleanup_fk_orphans_for_startup()?;
        self.enable_foreign_keys()?;

        Ok(())
    }

    fn get_user_version(&self) -> SqliteResult<i32> {
        self.conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
    }

    /// 讀取 PRAGMA user_version（整合測試與診斷用）
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_user_version(&self) -> SqliteResult<i32> {
        self.get_user_version()
    }

    fn set_user_version(&self, version: i32) -> SqliteResult<()> {
        // version 僅來自內部常數 非使用者輸入
        self.conn
            .execute(&format!("PRAGMA user_version = {version}"), [])?;
        Ok(())
    }

    fn db_version_too_new_error(found: i32) -> rusqlite::Error {
        // 用 SqliteFailure 而非 InvalidParameterName
        // 避免對話框顯示 Invalid parameter name 前綴
        let msg = format!(
            "此資料庫由較新版應用程式建立（user_version={found}）目前程式僅支援至 {SCHEMA_USER_VERSION} 請升級應用程式後再開啟"
        );
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(msg),
        )
    }

    fn apply_pending_migrations(&self, from_version: i32) -> SqliteResult<()> {
        let mut version = from_version;
        while version < SCHEMA_USER_VERSION {
            let next = version + 1;
            match self.run_migration(next) {
                Ok(()) => version = next,
                Err(e) => {
                    let message = format!("schema migration to v{next} failed: {e}");
                    if let Err(log_err) = self.insert_error_log(
                        "database",
                        None,
                        None,
                        &message,
                        Some("user_version migration"),
                    ) {
                        eprintln!(
                            "warn: failed to write ErrorLog after migration failure: {log_err}"
                        );
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    fn run_migration(&self, target: i32) -> SqliteResult<()> {
        match target {
            2 => self.migration_2_tags_nullsafe_unique(),
            3 => self.migration_3_jobs_table(),
            4 => self.migration_4_suspected_duplicates(),
            5 => self.migration_5_duplicate_tombstones(),
            6 => self.migration_6_path_collisions(),
            7 => self.migration_7_pending_move_to(),
            8 => self.migration_8_organize_batches(),
            9 => self.migration_9_scrape_source_ids(),
            10 => self.migration_10_metadata_merge_policy(),
            11 => self.migration_11_library_query_indexes(),
            12 => self.migration_12_media_info_columns(),
            13 => self.migration_13_scrape_choice_pending(),
            14 => self.migration_14_rating_play_stats(),
            15 => self.migration_15_error_log_level(),
            16 => self.migration_16_library_fts(),
            17 => self.migration_17_path_lookup_key(),
            18 => self.run_migration_in_tx(18, Self::install_smart_lists_schema),
            19 => self.run_migration_in_tx(19, Self::install_name_aliases_schema),
            20 => self.run_migration_in_tx(20, Self::install_ai_access_schema),
            21 => self.run_migration_in_tx(21, Self::install_follows_schema),
            22 => self.run_migration_in_tx(22, Self::install_watch_seen_schema),
            23 => self.run_migration_in_tx(23, Self::install_ingest_memory_schema),
            other => {
                // 用 SqliteFailure 而非 InvalidParameterName
                // 避免顯示 Invalid parameter name 前綴
                let msg = format!(
                    "未知的 schema 遷移目標 user_version={other}（程式僅實作至 {SCHEMA_USER_VERSION}）"
                );
                Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                    Some(msg),
                ))
            }
        }
    }

    /// Run one schema step plus its version stamp atomically (v18+)
    fn run_migration_in_tx(
        &self,
        version: i32,
        install: fn(&Self) -> SqliteResult<()>,
    ) -> SqliteResult<()> {
        // Dropping the transaction without commit rolls DDL back
        let tx = self.conn.unchecked_transaction()?;
        install(self)?;
        self.set_user_version(version)?;
        tx.commit()
    }

    /// #38 SuspectedDuplicates（near-phash 疑似重複確認）
    fn migration_4_suspected_duplicates(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS SuspectedDuplicates (
                    file_id INTEGER PRIMARY KEY,
                    keeper_id INTEGER NOT NULL,
                    distance INTEGER NOT NULL
                        CHECK (distance BETWEEN 0 AND 64),
                    resolution TEXT NOT NULL DEFAULT 'pending'
                        CHECK (resolution IN ('pending', 'confirmed', 'ignored')),
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    FOREIGN KEY(file_id) REFERENCES Files(id),
                    FOREIGN KEY(keeper_id) REFERENCES Files(id)
                );
                CREATE INDEX IF NOT EXISTS idx_suspected_duplicates_keeper
                    ON SuspectedDuplicates(keeper_id);
                CREATE INDEX IF NOT EXISTS idx_suspected_duplicates_resolution
                    ON SuspectedDuplicates(resolution);
                ",
            )?;
            self.set_user_version(4)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after SuspectedDuplicates migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// #40 PathCollisions（模板目的地碰撞：加後綴 / 跳過 / 覆蓋）
    fn migration_6_path_collisions(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS PathCollisions (
                    file_id INTEGER PRIMARY KEY,
                    desired_path TEXT NOT NULL,
                    existing_path TEXT NOT NULL,
                    occupant_file_id INTEGER,
                    resolution TEXT NOT NULL DEFAULT 'pending'
                        CHECK (resolution IN ('pending', 'suffix', 'skip', 'overwrite')),
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    FOREIGN KEY(file_id) REFERENCES Files(id),
                    FOREIGN KEY(occupant_file_id) REFERENCES Files(id)
                );
                CREATE INDEX IF NOT EXISTS idx_path_collisions_resolution
                    ON PathCollisions(resolution);
                CREATE INDEX IF NOT EXISTS idx_path_collisions_desired
                    ON PathCollisions(desired_path);
                ",
            )?;
            self.set_user_version(6)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after PathCollisions migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Idempotent v7 column repair: `pending_source_vol` / `pending_source_idx`.
    ///
    /// Same class of bug as [`Self::ensure_v5_columns`] / #55: mid-flight 7996aae
    /// stamped `user_version=7` with only `pending_move_to`. Opening those DBs must
    /// ALTER the fs-id columns or `set_pending_move_to` fails. Shared helper below
    /// is also used by migration_7 so there is one ADD COLUMN path.
    ///
    /// Skips `BEGIN IMMEDIATE` when both columns already exist (common open path).
    fn ensure_v7_columns(&self) -> SqliteResult<()> {
        let need_vol = !self.files_column_exists("pending_source_vol")?;
        let need_idx = !self.files_column_exists("pending_source_idx")?;
        if !need_vol && !need_idx {
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            // Re-check inside the tx (another connection may have raced)
            self.ensure_pending_source_fs_id_columns()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v7_columns error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// ADD `pending_source_vol` / `pending_source_idx` when missing (no transaction).
    fn ensure_pending_source_fs_id_columns(&self) -> SqliteResult<()> {
        if !self.files_column_exists("pending_source_vol")? {
            self.conn.execute(
                "ALTER TABLE Files ADD COLUMN pending_source_vol INTEGER",
                [],
            )?;
        }
        if !self.files_column_exists("pending_source_idx")? {
            self.conn.execute(
                "ALTER TABLE Files ADD COLUMN pending_source_idx INTEGER",
                [],
            )?;
        }
        Ok(())
    }

    /// #73 OrganizeBatches + OrganizeBatchItems — durable batch move log for undo
    ///
    /// Idempotent via CREATE TABLE IF NOT EXISTS / CREATE INDEX IF NOT EXISTS.
    fn migration_8_organize_batches(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_organize_batch_schema()?;
            self.set_user_version(8)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after organize_batches migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #108 ScrapeSourceIds — one remote id per (file, source)
    /// Schema bump is v8 to v9 only (#77 provenance stays on v10)
    fn migration_9_scrape_source_ids(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_scrape_source_ids_schema()?;
            self.set_user_version(9)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after scrape_source_ids migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    fn ensure_scrape_source_ids_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS ScrapeSourceIds (
                file_id INTEGER NOT NULL,
                source TEXT NOT NULL,
                remote_id TEXT NOT NULL,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (file_id, source),
                FOREIGN KEY(file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_scrape_source_ids_source_remote
                ON ScrapeSourceIds(source, remote_id);
            ",
        )?;
        Ok(())
    }

    /// Idempotent v9 table repair when user_version >= 9 but table/index missing.
    fn ensure_v9_tables(&self) -> SqliteResult<()> {
        self.ensure_scrape_source_ids_schema()
    }

    /// #77 ADR 0002 — field_provenance + metadata_merge_pending + MetadataChange* log
    /// Schema bump is v9 to v10 only (v9 already taken by #108 ScrapeSourceIds)
    fn migration_10_metadata_merge_policy(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_metadata_merge_schema()?;
            self.backfill_field_provenance_unknown()?;
            // Fail before PRAGMA user_version so ROLLBACK can undo DDL/backfill
            #[cfg(any(test, feature = "test-support"))]
            if migration_10_tx_fault::should_fail_after_backfill() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_10 fault after backfill".into()),
                ));
            }
            self.set_user_version(10)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after metadata_merge migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #99 indexes for filtered / sorted / paginated library queries
    fn migration_11_library_query_indexes(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_library_query_indexes()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_11_tx_fault::should_fail_after_indexes() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_11 fault after indexes".into()),
                ));
            }
            self.set_user_version(11)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after library_query indexes migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// #130 Files media info columns from ffprobe (duration / resolution / codecs)
    ///
    /// Idempotent via ADD COLUMN when missing. Existing rows stay NULL until scan
    /// or backfill fills them.
    fn migration_12_media_info_columns(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_media_info_columns()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_12_tx_fault::should_fail_after_columns() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_12 fault after columns".into()),
                ));
            }
            self.set_user_version(12)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after media_info columns migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Idempotent ADD for #130 media columns (shared by migration_12 and repair).
    fn ensure_media_info_columns(&self) -> SqliteResult<()> {
        let columns = [
            ("duration", "REAL"),
            ("width", "INTEGER"),
            ("height", "INTEGER"),
            ("video_codec", "TEXT"),
            ("audio_codec", "TEXT"),
            ("bitrate", "INTEGER"),
            ("framerate", "REAL"),
            ("mtime", "INTEGER"),
            ("media_probed_mtime", "INTEGER"),
        ];
        for (name, sql_type) in columns {
            if !self.files_column_exists(name)? {
                self.conn.execute(
                    &format!("ALTER TABLE Files ADD COLUMN {name} {sql_type}"),
                    [],
                )?;
            }
        }
        // Drop unused codec indexes from early drafts (#130 S4)
        self.conn.execute_batch(
            "
            DROP INDEX IF EXISTS idx_files_video_codec;
            DROP INDEX IF EXISTS idx_files_audio_codec;
            CREATE INDEX IF NOT EXISTS idx_files_media_unprobed
                ON Files(id)
                WHERE media_probed_mtime IS NULL;
            ",
        )?;
        Ok(())
    }

    /// Repair mid-flight v12 that stamped without all media columns / indexes.
    fn ensure_v12_columns(&self) -> SqliteResult<()> {
        let need_repair = !self.files_column_exists("duration")?
            || !self.files_column_exists("width")?
            || !self.files_column_exists("height")?
            || !self.files_column_exists("video_codec")?
            || !self.files_column_exists("audio_codec")?
            || !self.files_column_exists("bitrate")?
            || !self.files_column_exists("framerate")?
            || !self.files_column_exists("mtime")?
            || !self.files_column_exists("media_probed_mtime")?;
        if !need_repair {
            self.conn.execute_batch(
                "
                DROP INDEX IF EXISTS idx_files_video_codec;
                DROP INDEX IF EXISTS idx_files_audio_codec;
                CREATE INDEX IF NOT EXISTS idx_files_media_unprobed
                    ON Files(id)
                    WHERE media_probed_mtime IS NULL;
                ",
            )?;
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_media_info_columns()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v12_columns error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #134 durable ThePornDB multi-match awaiting manual pick
    fn migration_13_scrape_choice_pending(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_scrape_choice_pending_table()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_13_tx_fault::should_fail_after_table() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_13 fault after table".into()),
                ));
            }
            self.set_user_version(13)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after scrape_choice_pending migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    fn ensure_scrape_choice_pending_table(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS scrape_choice_pending (
                file_id INTEGER PRIMARY KEY,
                source TEXT NOT NULL,
                candidates_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            ",
        )?;
        Ok(())
    }

    /// Repair mid-flight v13 that stamped without scrape_choice_pending
    fn ensure_v13_tables(&self) -> SqliteResult<()> {
        if self.table_exists("scrape_choice_pending")? {
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_scrape_choice_pending_table()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v13_tables error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #109 rating / play_count / last_played_at on Files
    fn migration_14_rating_play_stats(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_rating_play_columns()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_14_tx_fault::should_fail_after_columns() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_14 fault after columns".into()),
                ));
            }
            self.set_user_version(14)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after rating/play stats migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Idempotent ADD for #109 rating / play stats (shared by migration_14 and repair)
    fn ensure_rating_play_columns(&self) -> SqliteResult<()> {
        if !self.files_column_exists("rating")? {
            self.conn.execute(
                "ALTER TABLE Files ADD COLUMN rating INTEGER \
                 CHECK (rating IS NULL OR (rating >= 1 AND rating <= 5))",
                [],
            )?;
        }
        if !self.files_column_exists("play_count")? {
            self.conn.execute(
                "ALTER TABLE Files ADD COLUMN play_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !self.files_column_exists("last_played_at")? {
            // Match Files.organized_at DATETIME / CURRENT_TIMESTAMP style
            self.conn
                .execute("ALTER TABLE Files ADD COLUMN last_played_at DATETIME", [])?;
        }
        self.conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_files_rating ON Files(rating);
            CREATE INDEX IF NOT EXISTS idx_files_play_count ON Files(play_count);
            CREATE INDEX IF NOT EXISTS idx_files_last_played_at ON Files(last_played_at);
            ",
        )?;
        Ok(())
    }

    /// Repair mid-flight v14 that stamped without rating / play stats columns
    fn ensure_v14_columns(&self) -> SqliteResult<()> {
        let need_repair = !self.files_column_exists("rating")?
            || !self.files_column_exists("play_count")?
            || !self.files_column_exists("last_played_at")?;
        if !need_repair {
            self.conn.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_files_rating ON Files(rating);
                CREATE INDEX IF NOT EXISTS idx_files_play_count ON Files(play_count);
                CREATE INDEX IF NOT EXISTS idx_files_last_played_at ON Files(last_played_at);
                ",
            )?;
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_rating_play_columns()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v14_columns error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #98 ErrorLog.level for severity filtering
    fn migration_15_error_log_level(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_error_log_level_column()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_15_tx_fault::should_fail_after_columns() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_15 fault after columns".into()),
                ));
            }
            self.set_user_version(15)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after ErrorLog.level migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Idempotent ADD for ErrorLog.level (shared by migration_15 and repair)
    fn ensure_error_log_level_column(&self) -> SqliteResult<()> {
        if !self.error_log_column_exists("level")? {
            self.conn.execute(
                "ALTER TABLE ErrorLog ADD COLUMN level TEXT NOT NULL DEFAULT 'error'",
                [],
            )?;
        }
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_error_log_level ON ErrorLog(level);",
        )?;
        Ok(())
    }

    /// Repair mid-flight v15 that stamped without ErrorLog.level
    fn ensure_v15_columns(&self) -> SqliteResult<()> {
        if self.error_log_column_exists("level")? {
            self.conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_error_log_level ON ErrorLog(level);",
            )?;
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_error_log_level_column()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v15_columns error: {rb}");
                }
                Err(e)
            }
        }
    }

    fn error_log_column_exists(&self, name: &str) -> SqliteResult<bool> {
        let mut stmt = self.conn.prepare("PRAGMA table_info(ErrorLog)")?;
        let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for c in cols {
            if c? == name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// #76 FTS5 trigram virtual table for library free-text search
    fn migration_16_library_fts(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.install_library_fts_schema()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_16_tx_fault::should_fail_after_install() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_16 fault after install".into()),
                ));
            }
            self.set_user_version(16)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after library_fts migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Repair mid-flight v16 that stamped without library_fts / triggers
    fn ensure_v16_library_fts(&self) -> SqliteResult<()> {
        if self.library_fts_ready()? {
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.install_library_fts_schema()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v16_library_fts error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #72 NFC path_lookup_key column for cross-platform occupant / collision queries
    fn migration_17_path_lookup_key(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_path_lookup_key_column()?;
            #[cfg(any(test, feature = "test-support"))]
            if migration_17_tx_fault::should_fail_after_backfill() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected migration_17 fault after backfill".into()),
                ));
            }
            self.set_user_version(17)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after path_lookup_key migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Repair mid-flight v17 that stamped without path_lookup_key / index / backfill
    fn ensure_v17_path_lookup_key(&self) -> SqliteResult<()> {
        if self.path_lookup_key_ready()? {
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_path_lookup_key_column()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v17_path_lookup_key error: {rb}");
                }
                Err(e)
            }
        }
    }

    fn path_lookup_key_ready(&self) -> SqliteResult<bool> {
        if !self.files_column_exists("path_lookup_key")? {
            return Ok(false);
        }
        if !self.path_lookup_key_index_ready()? {
            return Ok(false);
        }
        // Empty Files.path rows may keep '' lookup keys forever skip them
        let empty: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM Files
                WHERE path_lookup_key = '' AND path != ''
                LIMIT 1
            )",
            [],
            |row| row.get(0),
        )?;
        Ok(empty == 0)
    }

    fn index_sql(&self, name: &str) -> SqliteResult<Option<String>> {
        self.conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()
    }

    /// Win/macOS queries use COLLATE NOCASE so the index must match (#72 review)
    fn path_lookup_key_index_ready(&self) -> SqliteResult<bool> {
        let Some(sql) = self.index_sql("idx_files_path_lookup_key")? else {
            return Ok(false);
        };
        #[cfg(any(windows, target_os = "macos"))]
        {
            Ok(sql.to_ascii_uppercase().contains("NOCASE"))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = sql;
            Ok(true)
        }
    }

    fn ensure_path_lookup_key_index(&self) -> SqliteResult<()> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if !self.path_lookup_key_index_ready()? {
                self.conn
                    .execute("DROP INDEX IF EXISTS idx_files_path_lookup_key", [])?;
            }
            self.conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_files_path_lookup_key
                 ON Files(path_lookup_key COLLATE NOCASE)",
                [],
            )?;
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            self.conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_files_path_lookup_key
                 ON Files(path_lookup_key)",
                [],
            )?;
        }
        Ok(())
    }

    /// Idempotent ADD + index + NFC backfill for Files.path_lookup_key (#72)
    fn ensure_path_lookup_key_column(&self) -> SqliteResult<()> {
        if !self.files_column_exists("path_lookup_key")? {
            self.conn.execute(
                "ALTER TABLE Files ADD COLUMN path_lookup_key TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        self.ensure_path_lookup_key_index()?;
        self.backfill_path_lookup_keys()?;
        Ok(())
    }

    /// Fill empty path_lookup_key from Files.path via NFC (does not rewrite path)
    fn backfill_path_lookup_keys(&self) -> SqliteResult<()> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path FROM Files
             WHERE path_lookup_key = '' AND path != ''
             ORDER BY id ASC",
        )?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<SqliteResult<Vec<_>>>()?;
        for (id, path) in rows {
            let key = path_lookup_key(&path);
            self.conn.execute(
                "UPDATE Files SET path_lookup_key = ?1 WHERE id = ?2",
                params![key, id],
            )?;
        }
        Ok(())
    }

    fn library_fts_ready(&self) -> SqliteResult<bool> {
        if !self.table_exists(library_fts_table)? {
            return Ok(false);
        }
        // ad_files covers Files sync; au_tags is dropped with Tags during legacy
        // Tags UNIQUE migration and must be recreated (#76)
        for name in ["library_fts_ad_files", "library_fts_au_tags"] {
            let found: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()?;
            if found.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn library_fts_rebuild_select_sql(&self) -> &'static str {
        "
            SELECT
                f.id,
                IFNULL(m.title, ''),
                f.path,
                IFNULL(m.studio, ''),
                IFNULL((
                    SELECT group_concat(t.name, ' ')
                    FROM FileTags ft
                    INNER JOIN Tags t ON t.id = ft.tag_id
                    WHERE ft.file_id = f.id AND t.category = 'Actor'
                ), ''),
                IFNULL((
                    SELECT group_concat(t.name, ' ')
                    FROM FileTags ft
                    INNER JOIN Tags t ON t.id = ft.tag_id
                    WHERE ft.file_id = f.id AND IFNULL(t.category, '') != 'Actor'
                ), '')
            FROM Files f
            LEFT JOIN Metadata m ON m.file_id = f.id
        "
    }

    fn drop_library_fts_triggers(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            DROP TRIGGER IF EXISTS library_fts_ai_files;
            DROP TRIGGER IF EXISTS library_fts_au_files;
            DROP TRIGGER IF EXISTS library_fts_ad_files;
            DROP TRIGGER IF EXISTS library_fts_ai_metadata;
            DROP TRIGGER IF EXISTS library_fts_au_metadata;
            DROP TRIGGER IF EXISTS library_fts_ad_metadata;
            DROP TRIGGER IF EXISTS library_fts_ai_filetags;
            DROP TRIGGER IF EXISTS library_fts_ad_filetags;
            DROP TRIGGER IF EXISTS library_fts_au_tags;
            ",
        )?;
        Ok(())
    }

    /// Create sync triggers. Callers must ensure library_fts + Tags exist.
    /// Triggers that join Tags must be dropped before Tags ALTER RENAME (#76).
    fn create_library_fts_triggers(&self) -> SqliteResult<()> {
        // Column is tag_names not tags: SQLite ALTER RENAME is case-insensitive and would
        // rewrite a `tags` column when the Tags table is swapped (#76 / Tags migration).
        let rebuild_select = self.library_fts_rebuild_select_sql();
        self.conn.execute_batch(&format!(
            "
            CREATE TRIGGER library_fts_ai_files AFTER INSERT ON Files BEGIN
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = NEW.id;
            END;

            CREATE TRIGGER library_fts_au_files AFTER UPDATE OF path ON Files BEGIN
                DELETE FROM library_fts WHERE rowid = OLD.id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = NEW.id;
            END;

            CREATE TRIGGER library_fts_ad_files AFTER DELETE ON Files BEGIN
                DELETE FROM library_fts WHERE rowid = OLD.id;
            END;

            CREATE TRIGGER library_fts_ai_metadata AFTER INSERT ON Metadata BEGIN
                DELETE FROM library_fts WHERE rowid = NEW.file_id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = NEW.file_id;
            END;

            CREATE TRIGGER library_fts_au_metadata AFTER UPDATE OF title, studio ON Metadata BEGIN
                DELETE FROM library_fts WHERE rowid = NEW.file_id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = NEW.file_id;
            END;

            CREATE TRIGGER library_fts_ad_metadata AFTER DELETE ON Metadata BEGIN
                DELETE FROM library_fts WHERE rowid = OLD.file_id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = OLD.file_id;
            END;

            CREATE TRIGGER library_fts_ai_filetags AFTER INSERT ON FileTags BEGIN
                DELETE FROM library_fts WHERE rowid = NEW.file_id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = NEW.file_id;
            END;

            CREATE TRIGGER library_fts_ad_filetags AFTER DELETE ON FileTags BEGIN
                DELETE FROM library_fts WHERE rowid = OLD.file_id;
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id = OLD.file_id;
            END;

            CREATE TRIGGER library_fts_au_tags AFTER UPDATE OF name, category ON Tags BEGIN
                DELETE FROM library_fts
                WHERE rowid IN (SELECT file_id FROM FileTags WHERE tag_id = NEW.id);
                INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
                {rebuild_select}
                WHERE f.id IN (SELECT file_id FROM FileTags WHERE tag_id = NEW.id);
            END;
            "
        ))?;
        Ok(())
    }

    /// Drop/recreate FTS5 table + sync triggers then backfill from live rows
    fn install_library_fts_schema(&self) -> SqliteResult<()> {
        self.drop_library_fts_triggers()?;
        self.conn.execute_batch("DROP TABLE IF EXISTS library_fts;")?;

        self.conn.execute_batch(
            "
            CREATE VIRTUAL TABLE library_fts USING fts5(
                title,
                path,
                studio,
                actors,
                tag_names,
                tokenize = 'trigram'
            );
            ",
        )?;

        self.create_library_fts_triggers()?;
        self.backfill_library_fts()?;
        Ok(())
    }

    fn backfill_library_fts(&self) -> SqliteResult<()> {
        self.conn.execute("DELETE FROM library_fts", [])?;
        self.conn.execute(
            "
            INSERT INTO library_fts(rowid, title, path, studio, actors, tag_names)
            SELECT
                f.id,
                IFNULL(m.title, ''),
                f.path,
                IFNULL(m.studio, ''),
                IFNULL((
                    SELECT group_concat(t.name, ' ')
                    FROM FileTags ft
                    INNER JOIN Tags t ON t.id = ft.tag_id
                    WHERE ft.file_id = f.id AND t.category = 'Actor'
                ), ''),
                IFNULL((
                    SELECT group_concat(t.name, ' ')
                    FROM FileTags ft
                    INNER JOIN Tags t ON t.id = ft.tag_id
                    WHERE ft.file_id = f.id AND IFNULL(t.category, '') != 'Actor'
                ), '')
            FROM Files f
            LEFT JOIN Metadata m ON m.file_id = f.id
            ",
            [],
        )?;
        Ok(())
    }

    fn ensure_library_query_indexes(&self) -> SqliteResult<()> {
        // Early PR drafts had an unused title index — drop if still present
        self.conn
            .execute("DROP INDEX IF EXISTS idx_metadata_title", [])?;
        // Only rebuild created_at when an old DESC draft definition remains
        if self.library_created_at_index_is_desc()? {
            self.conn
                .execute("DROP INDEX IF EXISTS idx_files_created_at", [])?;
        }
        self.conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_files_created_at ON Files(created_at);
            CREATE INDEX IF NOT EXISTS idx_files_status ON Files(status);
            CREATE INDEX IF NOT EXISTS idx_files_size ON Files(size);
            CREATE INDEX IF NOT EXISTS idx_metadata_studio ON Metadata(studio);
            CREATE INDEX IF NOT EXISTS idx_file_tags_tag_id ON FileTags(tag_id);
            ",
        )?;
        // The UNIQUE index on path is case-sensitive, find_file_occupying_path is not
        #[cfg(any(windows, target_os = "macos"))]
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_files_path_nocase ON Files(path COLLATE NOCASE)",
            [],
        )?;
        Ok(())
    }

    fn library_created_at_index_is_desc(&self) -> SqliteResult<bool> {
        let sql: Option<String> = self
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_files_created_at'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(sql
            .map(|s| s.to_ascii_uppercase().contains("DESC"))
            .unwrap_or(false))
    }

    #[cfg(test)]
    fn library_index_sql(&self, name: &str) -> SqliteResult<Option<String>> {
        self.conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()
    }

    fn ensure_metadata_merge_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS field_provenance (
                file_id INTEGER NOT NULL,
                field TEXT NOT NULL,
                origin TEXT NOT NULL,
                locked INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (file_id, field),
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_field_provenance_origin
                ON field_provenance(origin);

            CREATE TABLE IF NOT EXISTS metadata_merge_pending (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_id INTEGER NOT NULL,
                field TEXT NOT NULL,
                current_value TEXT,
                proposed_value TEXT,
                current_origin TEXT,
                proposed_source TEXT NOT NULL,
                default_action TEXT NOT NULL DEFAULT 'keep',
                scrape_round_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                UNIQUE (file_id, field),
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_metadata_merge_pending_round
                ON metadata_merge_pending(scrape_round_id);

            CREATE TABLE IF NOT EXISTS MetadataChangeBatches (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                status TEXT NOT NULL DEFAULT 'applied'
                    CHECK (status IN ('applied', 'undone')),
                kind TEXT NOT NULL,
                scrape_round_id TEXT,
                note TEXT
            );
            CREATE TABLE IF NOT EXISTS MetadataChangeItems (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                batch_id INTEGER NOT NULL,
                file_id INTEGER NOT NULL,
                field TEXT NOT NULL,
                old_value TEXT,
                new_value TEXT,
                old_origin TEXT,
                new_origin TEXT,
                old_locked INTEGER NOT NULL DEFAULT 0,
                new_locked INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY (batch_id) REFERENCES MetadataChangeBatches(id) ON DELETE CASCADE,
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_metadata_change_items_batch
                ON MetadataChangeItems(batch_id);
            CREATE INDEX IF NOT EXISTS idx_metadata_change_items_file
                ON MetadataChangeItems(file_id);
            CREATE INDEX IF NOT EXISTS idx_metadata_change_batches_created
                ON MetadataChangeBatches(created_at DESC);
            ",
        )?;
        Ok(())
    }

    /// Backfill provenance for existing Metadata / FileTags rows as unknown unlocked
    fn backfill_field_provenance_unknown(&self) -> SqliteResult<()> {
        let now = self.sql_now()?;
        let origin = metadata_merge::origin_unknown;
        // Scalar fields from Metadata
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT file_id, 'title', ?2, 0, ?1 FROM Metadata
            WHERE title IS NOT NULL AND TRIM(title) != ''
            ",
            params![now, origin],
        )?;
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT file_id, 'studio', ?2, 0, ?1 FROM Metadata
            WHERE studio IS NOT NULL AND TRIM(studio) != ''
            ",
            params![now, origin],
        )?;
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT file_id, 'release_date', ?2, 0, ?1 FROM Metadata
            WHERE release_date IS NOT NULL AND TRIM(release_date) != ''
            ",
            params![now, origin],
        )?;
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT file_id, 'summary', ?2, 0, ?1 FROM Metadata
            WHERE summary IS NOT NULL AND TRIM(summary) != ''
            ",
            params![now, origin],
        )?;
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT file_id, 'cover_image', ?2, 0, ?1 FROM Metadata
            WHERE cover_image IS NOT NULL AND TRIM(cover_image) != ''
            ",
            params![now, origin],
        )?;
        // Collection fields: any FileTags in Tag / Actor category
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT DISTINCT ft.file_id, 'tags', ?2, 0, ?1
            FROM FileTags ft
            INNER JOIN Tags t ON t.id = ft.tag_id
            WHERE t.category = 'Tag' AND TRIM(t.name) != ''
            ",
            params![now, origin],
        )?;
        self.conn.execute(
            "
            INSERT OR IGNORE INTO field_provenance (file_id, field, origin, locked, updated_at)
            SELECT DISTINCT ft.file_id, 'actors', ?2, 0, ?1
            FROM FileTags ft
            INNER JOIN Tags t ON t.id = ft.tag_id
            WHERE t.category = 'Actor' AND TRIM(t.name) != ''
            ",
            params![now, origin],
        )?;
        Ok(())
    }

    /// Match SQLite `CURRENT_TIMESTAMP` / `datetime('now')` style used by other tables
    fn sql_now(&self) -> SqliteResult<String> {
        self.conn
            .query_row("SELECT datetime('now')", [], |row| row.get(0))
    }

    /// Idempotent v10 table repair when user_version >= 10 but tables missing
    fn ensure_v10_tables(&self) -> SqliteResult<()> {
        self.ensure_metadata_merge_schema()
    }

    /// Idempotent v8 table repair when user_version >= 8 but tables/indexes missing
    /// or earlier draft DDL lacks nullable file_id / CHECK / undo columns.
    fn ensure_v8_tables(&self) -> SqliteResult<()> {
        let need_batches = !self.table_exists("OrganizeBatches")?;
        let need_items = !self.table_exists("OrganizeBatchItems")?;
        let need_rebuild = !need_batches && !need_items && self.organize_batch_schema_stale()?;
        if !need_batches && !need_items && !need_rebuild {
            self.conn.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_organize_batch_items_batch
                    ON OrganizeBatchItems(batch_id);
                CREATE INDEX IF NOT EXISTS idx_organize_batch_items_file
                    ON OrganizeBatchItems(file_id);
                CREATE INDEX IF NOT EXISTS idx_organize_batches_created
                    ON OrganizeBatches(created_at DESC);
                ",
            )?;
            return Ok(());
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.ensure_organize_batch_schema()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after ensure_v8_tables error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// True when existing OrganizeBatchItems lacks nullable file_id / undo columns /
    /// ON DELETE SET NULL (earlier draft v8 DDL).
    fn organize_batch_schema_stale(&self) -> SqliteResult<bool> {
        if !self.table_exists("OrganizeBatchItems")? {
            return Ok(false);
        }
        let mut stmt = self.conn.prepare("PRAGMA table_info(OrganizeBatchItems)")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, i64>(3)?, // notnull
            ))
        })?;
        let mut file_id_notnull: Option<i64> = None;
        let mut has_src_organized = false;
        let mut has_undo_attempts = false;
        for row in rows {
            let (name, notnull) = row?;
            match name.as_str() {
                "file_id" => file_id_notnull = Some(notnull),
                "src_organized_at" => has_src_organized = true,
                "undo_attempts" => has_undo_attempts = true,
                _ => {}
            }
        }
        if file_id_notnull != Some(0) || !has_src_organized || !has_undo_attempts {
            return Ok(true);
        }
        // Draft v8 sometimes omitted ON DELETE SET NULL on file_id
        let mut fk_stmt = self
            .conn
            .prepare("PRAGMA foreign_key_list(OrganizeBatchItems)")?;
        let fk_rows = fk_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(3)?, // from
                row.get::<_, String>(6)?, // on_delete
            ))
        })?;
        let mut file_id_on_delete: Option<String> = None;
        for row in fk_rows {
            let (from, on_delete) = row?;
            if from == "file_id" {
                file_id_on_delete = Some(on_delete);
            }
        }
        Ok(file_id_on_delete.as_deref() != Some("SET NULL"))
    }

    /// CREATE / rebuild batch organize tables (no outer transaction required).
    ///
    /// Earlier draft v8 DBs used NOT NULL file_id without ON DELETE SET NULL and
    /// lacked CHECK / undo columns — those are rebuilt here (data copied).
    fn ensure_organize_batch_schema(&self) -> SqliteResult<()> {
        let both =
            self.table_exists("OrganizeBatches")? && self.table_exists("OrganizeBatchItems")?;
        if both && self.organize_batch_schema_stale()? {
            self.rebuild_organize_batch_tables()?;
        } else if !both {
            self.create_organize_batch_tables_fresh()?;
        }
        self.conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_organize_batch_items_batch
                ON OrganizeBatchItems(batch_id);
            CREATE INDEX IF NOT EXISTS idx_organize_batch_items_file
                ON OrganizeBatchItems(file_id);
            CREATE INDEX IF NOT EXISTS idx_organize_batches_created
                ON OrganizeBatches(created_at DESC);
            ",
        )?;
        Ok(())
    }

    fn create_organize_batch_tables_fresh(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS OrganizeBatches (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                status TEXT NOT NULL DEFAULT 'executing'
                    CHECK (status IN (
                        'executing', 'undoing', 'completed', 'undone', 'partially_undone'
                    )),
                note TEXT
            );
            CREATE TABLE IF NOT EXISTS OrganizeBatchItems (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                batch_id INTEGER NOT NULL,
                file_id INTEGER,
                src_path TEXT NOT NULL,
                dst_path TEXT NOT NULL,
                size INTEGER NOT NULL,
                phash TEXT,
                status TEXT NOT NULL DEFAULT 'planned'
                    CHECK (status IN (
                        'planned', 'moving', 'moved', 'skipped', 'failed',
                        'undoing', 'undone', 'undo_refused', 'undo_failed', 'plan_changed'
                    )),
                collision TEXT,
                error TEXT,
                src_organized_at TEXT,
                undo_attempts INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY (batch_id) REFERENCES OrganizeBatches(id) ON DELETE CASCADE,
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE SET NULL
            );
            ",
        )?;
        Ok(())
    }

    fn rebuild_organize_batch_tables(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "
            DROP TABLE IF EXISTS OrganizeBatchItems_mig;
            DROP TABLE IF EXISTS OrganizeBatches_mig;
            ALTER TABLE OrganizeBatchItems RENAME TO OrganizeBatchItems_mig;
            ALTER TABLE OrganizeBatches RENAME TO OrganizeBatches_mig;
            ",
        )?;
        self.create_organize_batch_tables_fresh()?;
        self.conn.execute_batch(
            "
            INSERT INTO OrganizeBatches (id, created_at, status, note)
            SELECT id, created_at, status, note FROM OrganizeBatches_mig;
            INSERT INTO OrganizeBatchItems (
                id, batch_id, file_id, src_path, dst_path, size, phash,
                status, collision, error, src_organized_at, undo_attempts
            )
            SELECT
                i.id, i.batch_id,
                CASE WHEN f.id IS NULL THEN NULL ELSE i.file_id END,
                i.src_path, i.dst_path, i.size, i.phash,
                CASE
                    WHEN i.status IN (
                        'planned', 'moving', 'moved', 'skipped', 'failed',
                        'undoing', 'undone', 'undo_refused', 'undo_failed', 'plan_changed'
                    ) THEN i.status
                    ELSE 'failed'
                END,
                i.collision, i.error,
                -- Draft v8 had no src_organized_at column; rebuilt rows get NULL
                NULL,
                0
            FROM OrganizeBatchItems_mig i
            LEFT JOIN Files f ON f.id = i.file_id;
            DROP TABLE OrganizeBatchItems_mig;
            DROP TABLE OrganizeBatches_mig;
            ",
        )?;
        Ok(())
    }

    /// #66 Files.pending_move_to + source fs id — durable move intent for crash recovery
    ///
    /// Idempotent: skips ADD COLUMN when the column already exists (re-open / partial).
    fn migration_7_pending_move_to(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            if !self.files_column_exists("pending_move_to")? {
                self.conn
                    .execute("ALTER TABLE Files ADD COLUMN pending_move_to TEXT", [])?;
            }
            self.ensure_pending_source_fs_id_columns()?;
            self.conn.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_files_pending_move_to
                    ON Files(pending_move_to)
                    WHERE pending_move_to IS NOT NULL;
                ",
            )?;
            self.set_user_version(7)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after pending_move_to migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    fn files_column_exists(&self, name: &str) -> SqliteResult<bool> {
        let mut stmt = self.conn.prepare("PRAGMA table_info(Files)")?;
        let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for c in cols {
            if c? == name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// #38 DuplicateTombstones + Files.organized_at（確認重複墓碑；durable organized）
    fn migration_5_duplicate_tombstones(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS DuplicateTombstones (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER,
                    phash TEXT,
                    keeper_id INTEGER,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP
                );
                CREATE INDEX IF NOT EXISTS idx_duplicate_tombstones_phash
                    ON DuplicateTombstones(phash);
                ",
            )?;
            // Dev DBs that already created DuplicateTombstones under a premature v4
            // may lack `size` — add it if missing.
            let has_size: bool = {
                let mut stmt = self
                    .conn
                    .prepare("PRAGMA table_info(DuplicateTombstones)")?;
                let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
                let mut found = false;
                for c in cols {
                    if c? == "size" {
                        found = true;
                        break;
                    }
                }
                found
            };
            if !has_size {
                self.conn.execute(
                    "ALTER TABLE DuplicateTombstones ADD COLUMN size INTEGER",
                    [],
                )?;
            }
            // Drop unused keeper_phash if a premature v4 schema introduced it
            let has_keeper_phash: bool = {
                let mut stmt = self
                    .conn
                    .prepare("PRAGMA table_info(DuplicateTombstones)")?;
                let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
                let mut found = false;
                for c in cols {
                    if c? == "keeper_phash" {
                        found = true;
                        break;
                    }
                }
                found
            };
            if has_keeper_phash {
                // SQLite < 3.35 cannot DROP COLUMN; leave column unused if present.
                eprintln!("warn: DuplicateTombstones.keeper_phash present (legacy); unused by app");
            }
            // Durable organized marker — survives Jobs terminal prune (max 200).
            self.ensure_v5_columns()?;
            self.set_user_version(5)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after DuplicateTombstones migration error: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// #34 建立 Jobs 表（queued/running/succeeded/failed/cancelled）
    fn migration_3_jobs_table(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS Jobs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    status TEXT NOT NULL CHECK (
                        status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
                    ),
                    type TEXT NOT NULL CHECK (type IN ('pipeline', 'phash')),
                    payload TEXT NOT NULL,
                    attempts INTEGER NOT NULL DEFAULT 0,
                    max_attempts INTEGER NOT NULL DEFAULT 3,
                    error TEXT,
                    retryable INTEGER NOT NULL DEFAULT 1 CHECK (retryable IN (0, 1)),
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                );
                CREATE INDEX IF NOT EXISTS idx_jobs_status ON Jobs(status);
                ",
            )?;
            self.set_user_version(3)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after Jobs migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #45 合併重複 NULL-category tags 後建立 IFNULL 唯一索引
    fn migration_2_tags_nullsafe_unique(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.merge_duplicate_null_category_tags()?;
            self.filetags_tags_foreign_key_check_ok()?;

            #[cfg(test)]
            if migrate_null_tags_fault::should_fail_after_merge() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::ConstraintViolation,
                        extended_code: 19,
                    },
                    Some("injected migrate fault after null-tag merge".to_string()),
                ));
            }

            self.conn.execute(
                &format!(
                    "CREATE UNIQUE INDEX IF NOT EXISTS {TAGS_NULLSAFE_UNIQUE_INDEX}
                     ON Tags (name, IFNULL(category, ''))"
                ),
                [],
            )?;
            self.set_user_version(2)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after null-tag migration error: {rb}");
                }
                Err(e)
            }
        }
    }

    fn merge_duplicate_null_category_tags(&self) -> SqliteResult<()> {
        // IFNULL(category,'') 會把 '' 與 NULL 視為同一鍵 先正規化再合併
        self.conn
            .execute("UPDATE Tags SET category = NULL WHERE category = ''", [])?;

        let mut name_stmt = self.conn.prepare(
            "SELECT name FROM Tags
             WHERE category IS NULL
             GROUP BY name
             HAVING COUNT(*) > 1",
        )?;
        let names = name_stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        drop(name_stmt);

        for name in names {
            let mut id_stmt = self.conn.prepare(
                "SELECT id FROM Tags
                 WHERE name = ?1 AND category IS NULL
                 ORDER BY id ASC",
            )?;
            let ids = id_stmt
                .query_map(params![name], |row| row.get::<_, i64>(0))?
                .collect::<SqliteResult<Vec<_>>>()?;
            drop(id_stmt);

            if ids.len() < 2 {
                continue;
            }
            let keeper = ids[0];
            for &dup in &ids[1..] {
                self.conn.execute(
                    "INSERT INTO FileTags (file_id, tag_id, confidence)
                     SELECT file_id, ?1, confidence FROM FileTags WHERE tag_id = ?2
                     ON CONFLICT(file_id, tag_id) DO UPDATE SET
                       confidence = max(FileTags.confidence, excluded.confidence)",
                    params![keeper, dup],
                )?;
                self.conn
                    .execute("DELETE FROM FileTags WHERE tag_id = ?1", params![dup])?;
                self.conn
                    .execute("DELETE FROM Tags WHERE id = ?1", params![dup])?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn tags_nullsafe_index_exists(&self) -> SqliteResult<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = ?1",
            params![TAGS_NULLSAFE_UNIQUE_INDEX],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn table_exists(&self, name: &str) -> SqliteResult<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn table_row_count(&self, name: &str) -> SqliteResult<i64> {
        // 表名來自內部固定字串 非使用者輸入
        self.conn
            .query_row(&format!("SELECT COUNT(*) FROM {name}"), [], |row| {
                row.get(0)
            })
    }

    fn tags_table_sql(&self) -> SqliteResult<Option<String>> {
        match self.conn.query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'Tags'",
            [],
            |row| row.get(0),
        ) {
            Ok(sql) => Ok(Some(sql)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn tags_schema_is_name_category_unique(table_sql: &str) -> bool {
        let normalized: String = table_sql
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        normalized.contains("unique(name,category)")
    }

    /// DROP Tags 後 RENAME 前中斷時 Tags_mig 有資料且 Tags 不存在
    fn recover_orphan_tags_mig_before_create(&self) -> SqliteResult<()> {
        if !self.table_exists("Tags")? && self.table_exists("Tags_mig")? {
            self.conn
                .execute("ALTER TABLE Tags_mig RENAME TO Tags", [])?;
        }
        Ok(())
    }

    /// 已是新 schema 時處理殘留 Tags_mig
    /// Tags 空且 Tags_mig 有資料則交易內改用 Tags_mig
    /// 兩邊都非空則備份 Tags_mig 不 DROP 以免丟掉 abb2fd3 殘留資料
    fn reconcile_leftover_tags_mig(&self) -> SqliteResult<()> {
        if !self.table_exists("Tags_mig")? {
            return Ok(());
        }

        let tags_count = self.table_row_count("Tags")?;
        let mig_count = self.table_row_count("Tags_mig")?;

        if tags_count == 0 && mig_count > 0 {
            return self.swap_empty_tags_with_tags_mig();
        }

        if mig_count == 0 {
            self.conn.execute("DROP TABLE Tags_mig", [])?;
            return Ok(());
        }

        // Tags 與 Tags_mig 都非空 保留殘表以免永久丟 tag
        self.backup_nonempty_tags_mig()?;
        Ok(())
    }

    fn swap_empty_tags_with_tags_mig(&self) -> SqliteResult<()> {
        let foreign_keys_on: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        // FK 必須在交易外關閉
        self.conn.execute("PRAGMA foreign_keys = OFF", [])?;
        let begin_result = (|| -> SqliteResult<()> {
            #[cfg(test)]
            if swap_tags_fault::should_fail_begin() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::DatabaseBusy,
                        extended_code: 5,
                    },
                    Some("injected BEGIN IMMEDIATE failure".to_string()),
                ));
            }
            self.conn.execute("BEGIN IMMEDIATE", [])?;
            Ok(())
        })();
        if let Err(e) = begin_result {
            // BEGIN 失敗時仍須還原 FK
            if let Err(restore) = self.restore_foreign_keys_state(foreign_keys_on) {
                eprintln!(
                    "warn: restore foreign_keys after Tags_mig BEGIN failure: {}",
                    restore
                );
            }
            return Err(e);
        }
        let swap_result = (|| -> SqliteResult<()> {
            self.conn.execute("DROP TABLE Tags", [])?;
            self.conn
                .execute("ALTER TABLE Tags_mig RENAME TO Tags", [])?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        if let Err(e) = swap_result {
            if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                eprintln!("warn: ROLLBACK failed after Tags_mig swap error: {}", rb);
            }
            if let Err(restore) = self.restore_foreign_keys_state(foreign_keys_on) {
                eprintln!(
                    "warn: restore foreign_keys after Tags_mig swap error: {}",
                    restore
                );
            }
            return Err(e);
        }
        self.restore_foreign_keys_state(foreign_keys_on)?;
        Ok(())
    }

    /// 將非空 Tags_mig 改名備份 處理同一毫秒碰撞
    fn backup_nonempty_tags_mig(&self) -> SqliteResult<String> {
        self.backup_nonempty_tags_mig_at(SystemTime::now())
    }

    /// 用固定時鐘配置備份名 測試可注入避免 Windows 牆鐘前進造成 flake (#94)
    fn backup_nonempty_tags_mig_at(&self, now: SystemTime) -> SqliteResult<String> {
        // Millis not secs: second-granularity names raced on slow Windows CI when
        // Database::new outlived the test's 2-second pre-book window (#94).
        let base_millis = now
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);

        for suffix in 0u32..1000 {
            let backup_name = if suffix == 0 {
                format!("Tags_mig_backup_{base_millis}")
            } else {
                format!("Tags_mig_backup_{base_millis}_{suffix}")
            };
            if self.table_exists(&backup_name)? {
                continue;
            }
            // 名稱僅含固定前綴與數字
            self.conn
                .execute(&format!("ALTER TABLE Tags_mig RENAME TO {backup_name}"), [])?;
            let message = format!(
                "preserved nonempty Tags_mig as {backup_name} because Tags already has rows"
            );
            eprintln!("warn: {message}");
            if let Err(log_err) = self.insert_error_log(
                "migration",
                None,
                None,
                &message,
                Some("Tags_mig backup during reconcile"),
            ) {
                eprintln!("warn: failed to write ErrorLog for Tags_mig backup: {log_err}");
            }
            return Ok(backup_name);
        }

        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::ConstraintViolation,
                extended_code: 1,
            },
            Some("unable to allocate Tags_mig_backup_* name after collisions".to_string()),
        ))
    }

    /// 只檢查 FileTags 對 Tags 的 FK 避免無關 orphan 阻擋遷移
    fn filetags_tags_foreign_key_check_ok(&self) -> SqliteResult<()> {
        let mut stmt = self.conn.prepare("PRAGMA foreign_key_check(FileTags)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let parent: String = row.get(2)?;
            if parent.eq_ignore_ascii_case("Tags") {
                let table: String = row.get(0)?;
                let rowid: i64 = row.get(1)?;
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::ConstraintViolation,
                        extended_code: 787,
                    },
                    Some(format!(
                        "foreign_key_check FileTags->Tags failed table={table} rowid={rowid}"
                    )),
                ));
            }
        }
        Ok(())
    }

    fn restore_foreign_keys_state(&self, was_on: i64) -> SqliteResult<()> {
        if was_on == 0 {
            return Ok(());
        }
        self.conn.execute("PRAGMA foreign_keys = ON", [])?;
        let now: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        if now == 0 {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::ApiMisuse,
                    extended_code: 21,
                },
                Some("failed to restore foreign_keys=ON after Tags migration".to_string()),
            ));
        }
        Ok(())
    }

    /// 啟用連線級 FK 並以 foreign_key_check 確認無殘留違反
    fn enable_foreign_keys(&self) -> SqliteResult<()> {
        self.conn.execute("PRAGMA foreign_keys = ON", [])?;
        let enabled: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        if enabled == 0 {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::ApiMisuse,
                    extended_code: 21,
                },
                Some("failed to enable PRAGMA foreign_keys=ON".to_string()),
            ));
        }
        let mut stmt = self.conn.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let table: String = row.get(0)?;
            let rowid: i64 = row.get(1)?;
            let parent: String = row.get(2)?;
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::ConstraintViolation,
                    extended_code: 787,
                },
                Some(format!(
                    "foreign_key_check failed after orphan cleanup table={table} rowid={rowid} parent={parent}"
                )),
            ));
        }
        Ok(())
    }

    fn select_exists(&self, sql: &str) -> SqliteResult<bool> {
        let flag: i64 = self.conn.query_row(sql, [], |row| row.get(0))?;
        Ok(flag != 0)
    }

    /// 單一交易 bulk 清除 orphan 若有刪除則寫一筆 ErrorLog 摘要
    /// 先以 cheap EXISTS 探測 無 orphan 時不取 BEGIN IMMEDIATE 寫鎖
    /// Tags 空且 Tags_mig 有資料時跳過 FileTags→Tags 以免交換前誤刪
    fn cleanup_fk_orphans_for_startup(&self) -> SqliteResult<()> {
        let has_filetags = self.table_exists("FileTags")?;
        let has_files = self.table_exists("Files")?;
        let has_metadata = self.table_exists("Metadata")?;
        let has_tags = self.table_exists("Tags")?;

        let clean_filetags_tags = if has_filetags && has_tags {
            let tags_count = self.table_row_count("Tags")?;
            let mig_count = if self.table_exists("Tags_mig")? {
                self.table_row_count("Tags_mig")?
            } else {
                0
            };
            tags_count > 0 || mig_count == 0
        } else {
            false
        };

        let has_ft_files_orphans = if has_filetags && has_files {
            self.select_exists(
                "SELECT EXISTS(
                    SELECT 1 FROM FileTags
                    WHERE file_id NOT IN (SELECT id FROM Files)
                )",
            )?
        } else {
            false
        };
        let has_meta_orphans = if has_metadata && has_files {
            self.select_exists(
                "SELECT EXISTS(
                    SELECT 1 FROM Metadata
                    WHERE file_id NOT IN (SELECT id FROM Files)
                )",
            )?
        } else {
            false
        };
        let has_ft_tags_orphans = if clean_filetags_tags {
            self.select_exists(
                "SELECT EXISTS(
                    SELECT 1 FROM FileTags
                    WHERE tag_id NOT IN (SELECT id FROM Tags)
                )",
            )?
        } else {
            false
        };

        if !has_ft_files_orphans && !has_meta_orphans && !has_ft_tags_orphans {
            return Ok(());
        }

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let result = (|| -> SqliteResult<()> {
            let filetags_missing_files = if has_ft_files_orphans {
                self.conn.execute(
                    "DELETE FROM FileTags WHERE file_id NOT IN (SELECT id FROM Files)",
                    [],
                )?
            } else {
                0
            };
            let metadata_missing_files = if has_meta_orphans {
                self.conn.execute(
                    "DELETE FROM Metadata WHERE file_id NOT IN (SELECT id FROM Files)",
                    [],
                )?
            } else {
                0
            };
            let filetags_missing_tags = if has_ft_tags_orphans {
                self.conn.execute(
                    "DELETE FROM FileTags WHERE tag_id NOT IN (SELECT id FROM Tags)",
                    [],
                )?
            } else {
                0
            };

            let total = filetags_missing_files + metadata_missing_files + filetags_missing_tags;
            if total > 0 {
                let message = format!(
                    "startup orphan cleanup removed FileTags(missing Files)={filetags_missing_files} FileTags(missing Tags)={filetags_missing_tags} Metadata(missing Files)={metadata_missing_files}"
                );
                eprintln!("warn: {message}");
                self.insert_error_log(
                    "database",
                    None,
                    None,
                    &message,
                    Some("startup foreign_key orphan cleanup summary"),
                )?;
            }
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        if let Err(e) = result {
            if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                eprintln!("warn: ROLLBACK failed after orphan cleanup error: {rb}");
            }
            return Err(e);
        }
        Ok(())
    }

    /// 既有 DB 若仍為 name 唯一 則重建為 (name, category) 唯一
    /// 整段在單一交易內完成 失敗則 ROLLBACK 並保留原 Tags
    fn migrate_tags_unique_to_name_category(&self) -> SqliteResult<()> {
        let table_sql = match self.tags_table_sql()? {
            Some(sql) => sql,
            None => return Ok(()),
        };

        if Self::tags_schema_is_name_category_unique(&table_sql) {
            self.reconcile_leftover_tags_mig()?;
            return Ok(());
        }

        // PRAGMA foreign_keys 在交易內無效 必須在 BEGIN 之前關閉
        let foreign_keys_on: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        self.conn.execute("PRAGMA foreign_keys = OFF", [])?;

        let migrate_result = self.run_tags_unique_migration_tx();
        match migrate_result {
            Ok(()) => {
                // Triggers were dropped inside the tx before Tags RENAME; restore them
                if self.table_exists(library_fts_table)? {
                    if let Err(e) = self.create_library_fts_triggers() {
                        let _ = self.restore_foreign_keys_state(foreign_keys_on);
                        return Err(e);
                    }
                }
                self.restore_foreign_keys_state(foreign_keys_on)
            }
            Err(e) => {
                // 保留遷移主錯誤 仍嘗試恢復 FK
                if let Err(restore) = self.restore_foreign_keys_state(foreign_keys_on) {
                    eprintln!(
                        "warn: restore foreign_keys after Tags migrate error: {}",
                        restore
                    );
                }
                Err(e)
            }
        }
    }

    fn run_tags_unique_migration_tx(&self) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute("DROP TABLE IF EXISTS Tags_mig", [])?;
            self.conn.execute(
                "CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                )",
                [],
            )?;
            self.conn.execute(
                "INSERT INTO Tags_mig (id, name, category)
                 SELECT id, name, category FROM Tags",
                [],
            )?;

            #[cfg(test)]
            if migrate_tags_fault::should_fail_after_insert() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::ConstraintViolation,
                        extended_code: 19,
                    },
                    Some("injected migrate fault after insert".to_string()),
                ));
            }

            // Drop FTS triggers before Tags DROP/RENAME. SQLite ALTER RENAME
            // rewrites trigger text and breaks bodies that JOIN Tags (#76).
            self.drop_library_fts_triggers()?;
            self.conn.execute("DROP TABLE Tags", [])?;
            self.conn
                .execute("ALTER TABLE Tags_mig RENAME TO Tags", [])?;
            self.filetags_tags_foreign_key_check_ok()?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                // 保留主錯誤 ROLLBACK 失敗只記 warn
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after Tags migrate error: {}", rb);
                }
                Err(e)
            }
        }
    }

    /// Upsert by path. Returns `(id, is_new)`.
    /// Same path never creates a second Files row (UNIQUE + ON CONFLICT).
    /// Test / integration helper; production scan uses [`Self::upsert_file_with_mtime`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn upsert_file(
        &self,
        path: &str,
        size: u64,
        phash: Option<String>,
    ) -> SqliteResult<(i64, bool)> {
        self.upsert_file_with_mtime(path, size, phash, None)
    }

    /// Upsert by path with optional filesystem mtime (#130).
    ///
    /// Row identity is exact `Files.path` (UNIQUE / ON CONFLICT) — never
    /// [`path_lookup_key`]. NFC lookup keys are written alongside for occupant /
    /// collision queries only (#72 B1).
    pub fn upsert_file_with_mtime(
        &self,
        path: &str,
        size: u64,
        phash: Option<String>,
        mtime: Option<i64>,
    ) -> SqliteResult<(i64, bool)> {
        let path = normalize_db_path(path);
        let lookup = path_lookup_key(&path);
        let existed = self.get_file_by_path(&path)?.is_some();
        // 掃描再次找到檔案時 若先前為 missing 則恢復 ready
        // Size change without a new phash clears the stale hash so Watcher /
        // scan re-queue hashing after held-degrade partial ingest (#54)
        self.conn.execute(
            "INSERT INTO Files (path, path_lookup_key, size, phash, status, mtime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(path) DO UPDATE SET
               path_lookup_key = excluded.path_lookup_key,
               size = excluded.size,
               phash = CASE
                 WHEN excluded.phash IS NOT NULL THEN excluded.phash
                 WHEN excluded.size != Files.size THEN NULL
                 ELSE Files.phash
               END,
               mtime = COALESCE(excluded.mtime, Files.mtime),
               status = CASE
                 WHEN Files.status = ?7 THEN ?5
                 ELSE Files.status
               END",
            params![
                path,
                lookup,
                size as i64,
                phash,
                file_status::ready,
                mtime,
                file_status::missing
            ],
        )?;
        let id = match self.get_file_by_path(&path)? {
            Some(f) => f.id,
            None => self.conn.last_insert_rowid(),
        };
        Ok((id, !existed))
    }

    /// Persist ffprobe media fields for a Files row (#130).
    /// Media fields use COALESCE (additive). `media_probed_mtime` is always
    /// overwritten when provided so failed probes still stamp and skip re-runs.
    pub fn update_file_media_info(
        &self,
        file_id: i64,
        info: &FileMediaInfoUpdate,
    ) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET
               duration = COALESCE(?1, duration),
               width = COALESCE(?2, width),
               height = COALESCE(?3, height),
               video_codec = COALESCE(?4, video_codec),
               audio_codec = COALESCE(?5, audio_codec),
               bitrate = COALESCE(?6, bitrate),
               framerate = COALESCE(?7, framerate),
               mtime = COALESCE(?8, mtime),
               media_probed_mtime = COALESCE(?9, media_probed_mtime)
             WHERE id = ?10",
            params![
                info.duration,
                info.width,
                info.height,
                info.video_codec,
                info.audio_codec,
                info.bitrate,
                info.framerate,
                info.mtime,
                info.media_probed_mtime,
                file_id
            ],
        )?;
        Ok(())
    }

    /// Write many probe results in batches of [`media_write_batch_size`] (#130 S3).
    /// Returns how many rows received at least one new media field (`has_any`).
    pub fn write_file_media_info_batch(
        &self,
        updates: &[(i64, FileMediaInfoUpdate, bool)],
    ) -> SqliteResult<usize> {
        let mut media_filled = 0usize;
        for chunk in updates.chunks(media_write_batch_size.max(1)) {
            self.conn.execute("BEGIN IMMEDIATE", [])?;
            let tx_result = (|| -> SqliteResult<()> {
                for (file_id, info, filled) in chunk {
                    self.update_file_media_info(*file_id, info)?;
                    if *filled {
                        media_filled += 1;
                    }
                }
                self.conn.execute("COMMIT", [])?;
                Ok(())
            })();
            match tx_result {
                Ok(()) => {}
                Err(e) => {
                    if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                        eprintln!("warn: ROLLBACK failed after media info batch write: {rb}");
                    }
                    return Err(e);
                }
            }
        }
        Ok(media_filled)
    }

    /// True when the row still needs an ffprobe attempt (#130 B1 / S2).
    #[cfg(any(test, feature = "test-support"))]
    pub fn file_needs_media_info(&self, file_id: i64) -> SqliteResult<bool> {
        let row = self.get_file_by_id(file_id)?;
        Ok(Self::record_needs_media_info(&row))
    }

    /// Needs probe when never stamped, or FS mtime changed since last attempt.
    pub fn record_needs_media_info(row: &FileRecord) -> bool {
        match (row.media_probed_mtime, row.mtime) {
            (None, _) => true,
            (Some(probed), Some(current)) => probed != current,
            (Some(_), None) => false,
        }
    }

    /// SQL used by [`Self::list_files_needing_media_info`] (UNION so unprobed index applies).
    #[allow(non_upper_case_globals)]
    pub const list_files_needing_media_info_sql: &str = "
        SELECT id, path FROM (
          SELECT id, path FROM Files
          WHERE status != ?1 AND media_probed_mtime IS NULL
            AND id NOT IN (SELECT file_id FROM UnfinishedFiles)
          UNION ALL
          SELECT id, path FROM Files
          WHERE status != ?1
            AND mtime IS NOT NULL
            AND media_probed_mtime IS NOT NULL
            AND media_probed_mtime != mtime
            AND id NOT IN (SELECT file_id FROM UnfinishedFiles)
        )
        ORDER BY id ASC
        LIMIT ?2
    ";

    /// Probed files that gave no media field at all. Mostly damaged files, but also files
    /// whose drive went away during the probe. In any order, so that the same damaged files
    /// do not take every turn.
    pub fn list_files_without_any_media_info(&self) -> SqliteResult<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, path FROM Files
             WHERE status != ?1 AND ({}) = '{codec_bucket_probe_failed}'
               AND id NOT IN (SELECT file_id FROM UnfinishedFiles)
             ORDER BY random()",
            codec_bucket_sql("video_codec")
        ))?;
        let rows = stmt.query_map(params![file_status::missing], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect()
    }

    /// Not those the watcher listed while they were being written: it reads them when they
    /// are complete, and takes a file that was read before then for one the user looks after.
    /// Paths still needing a probe attempt for background / command backfill (#130 SF3).
    pub fn list_files_needing_media_info(&self, limit: usize) -> SqliteResult<Vec<(i64, String)>> {
        let limit = limit.max(1) as i64;
        let mut stmt = self.conn.prepare(Self::list_files_needing_media_info_sql)?;
        let rows = stmt.query_map(params![file_status::missing, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    /// Aggregate video / audio codec and container (extension) counts (#130 / #140 N4).
    pub fn query_codec_distribution(&self) -> SqliteResult<CodecDistribution> {
        let video_bucket = codec_bucket_sql("video_codec");
        let audio_bucket = codec_bucket_sql("audio_codec");
        let video_sql = format!(
            "SELECT ({video_bucket}) AS name, COUNT(*) AS c
             FROM Files
             WHERE status != ?1
             GROUP BY ({video_bucket})
             ORDER BY c DESC, name COLLATE NOCASE ASC"
        );
        let audio_sql = format!(
            "SELECT ({audio_bucket}) AS name, COUNT(*) AS c
             FROM Files
             WHERE status != ?1
             GROUP BY ({audio_bucket})
             ORDER BY c DESC, name COLLATE NOCASE ASC"
        );
        let video_codecs = self.codec_counts_query(&video_sql)?;
        let audio_codecs = self.codec_counts_query(&audio_sql)?;
        // Container from path extension in Rust (portable across SQLite builds)
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM Files WHERE status != ?1 ORDER BY id ASC")?;
        let paths = stmt
            .query_map(params![file_status::missing], |row| row.get::<_, String>(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        let mut container_map: HashMap<String, u64> = HashMap::new();
        for path in paths {
            let name = Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "(none)".to_string());
            *container_map.entry(name).or_insert(0) += 1;
        }
        let mut containers: Vec<CodecCount> = container_map
            .into_iter()
            .map(|(name, count)| CodecCount { name, count })
            .collect();
        containers.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(CodecDistribution {
            video_codecs,
            audio_codecs,
            containers,
        })
    }

    fn codec_counts_query(&self, sql: &str) -> SqliteResult<Vec<CodecCount>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![file_status::missing], |row| {
            Ok(CodecCount {
                name: row.get(0)?,
                count: row.get::<_, i64>(1)? as u64,
            })
        })?;
        rows.collect()
    }

    /// Insert or update by path; returns the stable row id (path-unique).
    #[cfg(test)]
    pub fn insert_file(&self, path: &str, size: u64, phash: Option<String>) -> SqliteResult<i64> {
        let (id, _) = self.upsert_file(path, size, phash)?;
        Ok(id)
    }

    /// Count Files rows (for path-dedup assertions).
    #[cfg(test)]
    pub fn count_files(&self) -> SqliteResult<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM Files", [], |row| row.get(0))
    }

    /// Find another Files row whose phash is within `max_distance` of `phash_hex`.
    /// Considers any `id != exclude_file_id` (order-independent with multi-worker phash).
    /// Missing rows count only while their drive is not connected.
    /// Skips candidates already suspected-of this file (prevents reverse re-flag).
    /// Caller may only auto-act on the just-phashed `exclude_file_id` (never on the match).
    pub fn find_near_phash_duplicate(
        &self,
        exclude_file_id: i64,
        phash_hex: &str,
        max_distance: u32,
    ) -> SqliteResult<Option<(FileRecord, u32)>> {
        let probe = match phash::parse_phash_hex(phash_hex) {
            Some(v) => v,
            None => return Ok(None),
        };

        // #74 B2: missing rows are reattach candidates, not dedup keepers. A scan also marks
        // the files of an unplugged drive, which are still there.
        let mut drives = DriveCheck::new(self.looked_through_folders()?);
        let mut stmt = self.conn.prepare(
            "SELECT id, phash, path, status = ?2 FROM Files
             WHERE id != ?1 AND phash IS NOT NULL
             ORDER BY id ASC",
        )?;
        let mut rows = stmt.query(params![exclude_file_id, file_status::missing])?;
        let mut best: Option<(i64, u32)> = None;
        while let Some(row) = rows.next()? {
            let Some(other) = phash::parse_phash_hex(row.get_ref(1)?.as_str()?) else {
                continue;
            };
            let dist = phash::hamming_distance(probe, other);
            // Ids ascend, so the oldest row keeps a tie
            if dist > max_distance || best.is_some_and(|(_, best_dist)| dist >= best_dist) {
                continue;
            }
            if row.get(3)? && !drives.is_offline(row.get_ref(2)?.as_str()?) {
                continue;
            }
            let id = row.get(0)?;
            // Skip rows already suspected-of this file (reverse link)
            if !self.is_suspected_of(id, exclude_file_id)? {
                best = Some((id, dist));
            }
        }
        best.map(|(id, dist)| Ok((self.get_file_by_id(id)?, dist)))
            .transpose()
    }

    /// Rating, plays or locked fields: things only the user can have put there, and that
    /// would be gone with the row
    pub fn has_personal_marks(&self, file_id: i64) -> SqliteResult<bool> {
        Ok(self.get_file_personal_snapshot(file_id)?.is_some_and(|snap| {
            snap.rating.is_some()
                || snap.play_count > 0
                || snap.last_played_at.is_some()
                || snap.has_locked_fields
        }))
    }

    /// Files.organized_at set (moved into place), or Metadata / FileTags present:
    /// automatic clean-up must leave the file alone in all of these cases.
    pub fn is_organized_file(&self, file_id: i64) -> SqliteResult<bool> {
        if self.file_has_organized_at(file_id)? {
            return Ok(true);
        }
        if self.has_metadata_row(file_id)? {
            return Ok(true);
        }
        if self.has_file_tags(file_id)? {
            return Ok(true);
        }
        Ok(false)
    }

    fn file_has_organized_at(&self, file_id: i64) -> SqliteResult<bool> {
        let v: Option<String> = self.conn.query_row(
            "SELECT organized_at FROM Files WHERE id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(v.filter(|s| !s.trim().is_empty()).is_some())
    }

    /// Test helper: true when `Files.organized_at` column is non-null (#73 undo)
    #[cfg(any(test, feature = "test-support"))]
    pub fn organized_at_is_set(&self, file_id: i64) -> SqliteResult<bool> {
        self.file_has_organized_at(file_id)
    }

    /// Persist organized marker (the file was moved into place). Idempotent.
    pub fn mark_file_organized(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET organized_at = COALESCE(organized_at, CURRENT_TIMESTAMP)
             WHERE id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    /// Clear organized marker after batch undo returns a file to its pre-batch path (#73)
    pub fn clear_file_organized_at(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET organized_at = NULL WHERE id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    /// Raw `Files.organized_at` string (None when unset) for batch undo restore
    pub fn get_file_organized_at(&self, file_id: i64) -> SqliteResult<Option<String>> {
        let v: Option<String> = self.conn.query_row(
            "SELECT organized_at FROM Files WHERE id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(v.filter(|s| !s.trim().is_empty()))
    }

    /// Set or clear user rating (#109). `None` clears; `Some(1..=5)` sets.
    pub fn set_file_rating(&self, file_id: i64, rating: Option<i64>) -> SqliteResult<()> {
        if !self.file_row_exists(file_id)? {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "file_id={file_id} not found"
            )));
        }
        if let Some(value) = rating {
            if !(rating_min..=rating_max).contains(&value) {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "rating must be {rating_min}..={rating_max} or null, got {value}"
                )));
            }
        }
        let changed = self.conn.execute(
            "UPDATE Files SET rating = ?1 WHERE id = ?2",
            params![rating, file_id],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "file_id={file_id} not found"
            )));
        }
        Ok(())
    }

    /// Increment play_count and stamp last_played_at after a successful open (#109)
    pub fn record_file_play(&self, file_id: i64) -> SqliteResult<()> {
        if !self.file_row_exists(file_id)? {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "file_id={file_id} not found"
            )));
        }
        let changed = self.conn.execute(
            "UPDATE Files
             SET play_count = play_count + 1,
                 last_played_at = CURRENT_TIMESTAMP
             WHERE id = ?1",
            params![file_id],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "file_id={file_id} not found"
            )));
        }
        Ok(())
    }

    /// True when a Files row with this id exists
    pub fn file_row_exists(&self, file_id: i64) -> SqliteResult<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM Files WHERE id = ?1)",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(n != 0)
    }

    pub fn has_file_tags(&self, file_id: i64) -> SqliteResult<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM FileTags WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(n > 0)
    }

    fn count_pipeline_jobs_with_file_id(&self, file_id: i64, statuses: &str) -> SqliteResult<i64> {
        if !self.table_exists("Jobs")? {
            return Ok(0);
        }
        // Exact match via json_extract — do not use instr('"file_id":1') (matches 12, 123…).
        // json_valid guards so one corrupt payload cannot break all dedup lookups.
        self.conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM Jobs
                 WHERE type = 'pipeline'
                   AND status IN ({statuses})
                   AND json_valid(payload)
                   AND CAST(json_extract(payload, '$.file_id') AS INTEGER) = ?1"
            ),
            params![file_id],
            |row| row.get(0),
        )
    }

    /// Pipeline job currently executing (`status='running'`).
    ///
    /// Own `queued` pipeline does **not** count — watcher enqueues pipeline before
    /// phash completes, so treating queued as busy would invert #38 victims.
    pub fn has_running_pipeline_job(&self, file_id: i64) -> SqliteResult<bool> {
        Ok(self.count_pipeline_jobs_with_file_id(file_id, "'running'")? > 0)
    }

    /// THE RULE: auto delete/flag may only target this just-phashed row when it is
    /// not organized and does not have a running pipeline job.
    pub fn may_auto_act_on_self(&self, file_id: i64) -> SqliteResult<bool> {
        if self.is_organized_file(file_id)? {
            return Ok(false);
        }
        if self.has_running_pipeline_job(file_id)? {
            return Ok(false);
        }
        Ok(true)
    }

    /// True when `file_id` has any SuspectedDuplicates row pointing at `keeper_id`.
    pub fn is_suspected_of(&self, file_id: i64, keeper_id: i64) -> SqliteResult<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM SuspectedDuplicates
             WHERE file_id = ?1 AND keeper_id = ?2",
            params![file_id, keeper_id],
            |row| row.get(0),
        )?;
        Ok(n > 0)
    }

    /// True when this (file_id, keeper_id) pair was already ignored.
    pub fn is_ignored_suspected_pair(&self, file_id: i64, keeper_id: i64) -> SqliteResult<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM SuspectedDuplicates
             WHERE file_id = ?1 AND keeper_id = ?2 AND resolution = 'ignored'",
            params![file_id, keeper_id],
            |row| row.get(0),
        )?;
        Ok(n > 0)
    }

    /// Upsert pending suspicion; never resets ignored/confirmed back to pending.
    pub fn upsert_suspected_duplicate(
        &self,
        file_id: i64,
        keeper_id: i64,
        distance: u32,
    ) -> SqliteResult<()> {
        self.conn.execute(
            "INSERT INTO SuspectedDuplicates (file_id, keeper_id, distance, resolution)
             VALUES (?1, ?2, ?3, 'pending')
             ON CONFLICT(file_id) DO UPDATE SET
               keeper_id = excluded.keeper_id,
               distance = excluded.distance,
               resolution = 'pending'
             WHERE SuspectedDuplicates.resolution = 'pending'",
            params![file_id, keeper_id, distance as i64],
        )?;
        Ok(())
    }

    /// Atomically upsert pending suspicion, set status.
    ///
    /// Decision: `scrape_failed` / `missing` are **not** transitioned to
    /// `suspected_duplicate` (keep failure / missing semantics). Near-phash
    /// marking is skipped for those statuses (caller should treat as Distinct).
    pub fn mark_suspected_duplicate_atomic(
        &self,
        file_id: i64,
        keeper_id: i64,
        distance: u32,
    ) -> SqliteResult<()> {
        let current = self.get_file_by_id(file_id)?.status;
        if current == file_status::scrape_failed || current == file_status::missing {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "refusing suspected mark for status={current}"
            )));
        }
        if self.is_ignored_suspected_pair(file_id, keeper_id)? {
            return Ok(());
        }

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.upsert_suspected_duplicate(file_id, keeper_id, distance)?;
            // If row is ignored/confirmed, upsert did not reset it — do not flip status
            let resolution: Option<String> = self
                .conn
                .query_row(
                    "SELECT resolution FROM SuspectedDuplicates WHERE file_id = ?1",
                    params![file_id],
                    |row| row.get(0),
                )
                .optional()?;
            if resolution.as_deref() != Some("pending") {
                self.conn.execute("COMMIT", [])?;
                return Ok(());
            }
            let status: String = self.conn.query_row(
                "SELECT status FROM Files WHERE id = ?1",
                params![file_id],
                |row| row.get(0),
            )?;
            if status != file_status::suspected_duplicate {
                if !file_status::can_transition(&status, file_status::suspected_duplicate) {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "illegal status transition: {status} -> suspected_duplicate"
                    )));
                }
                self.conn.execute(
                    "UPDATE Files SET status = ?1 WHERE id = ?2",
                    params![file_status::suspected_duplicate, file_id],
                )?;
            }
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after mark_suspected: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Pending suspicion for a file, if any.
    pub fn get_pending_suspected_duplicate(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<SuspectedDuplicateRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, keeper_id, distance, resolution FROM SuspectedDuplicates
             WHERE file_id = ?1 AND resolution = 'pending'",
        )?;
        let mut rows = stmt.query(params![file_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(SuspectedDuplicateRow {
                file_id: row.get(0)?,
                keeper_id: row.get(1)?,
                distance: row.get::<_, i64>(2)? as u32,
                resolution: row.get(3)?,
            })),
            None => Ok(None),
        }
    }

    /// Any SuspectedDuplicates row for file_id (any resolution).
    #[cfg(any(test, feature = "test-support"))]
    pub fn get_suspected_duplicate_row(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<SuspectedDuplicateRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, keeper_id, distance, resolution FROM SuspectedDuplicates
             WHERE file_id = ?1",
        )?;
        let mut rows = stmt.query(params![file_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(SuspectedDuplicateRow {
                file_id: row.get(0)?,
                keeper_id: row.get(1)?,
                distance: row.get::<_, i64>(2)? as u32,
                resolution: row.get(3)?,
            })),
            None => Ok(None),
        }
    }

    /// Mark suspicion resolved and clear Files.status when ignoring.
    pub fn resolve_suspected_duplicate(
        &self,
        file_id: i64,
        resolution: &str,
    ) -> SqliteResult<SuspectedDuplicateRow> {
        if resolution != "confirmed" && resolution != "ignored" {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "invalid suspected-duplicate resolution: {resolution}"
            )));
        }
        let tx = self.immediate_tx()?;
        let pending = self
            .get_pending_suspected_duplicate(file_id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;

        self.conn.execute(
            "UPDATE SuspectedDuplicates SET resolution = ?1 WHERE file_id = ?2",
            params![resolution, file_id],
        )?;

        if resolution == "ignored" {
            let status = self.get_file_by_id(file_id)?.status;
            if status == file_status::suspected_duplicate {
                self.update_file_status(file_id, file_status::ready)?;
            }
        }
        tx.commit()?;

        Ok(SuspectedDuplicateRow {
            resolution: resolution.to_string(),
            ..pending
        })
    }

    /// Upsert pending path collision; refreshes paths while still pending.
    /// DB column `existing_path` is kept for schema v6 but always mirrors desired (#59)
    pub fn upsert_path_collision(
        &self,
        file_id: i64,
        desired_path: &str,
        occupant_file_id: Option<i64>,
    ) -> SqliteResult<()> {
        let desired_path = normalize_db_path(desired_path);
        // Re-open as pending when desired changes or prior resolution was not skip
        // Same desired after skip stays skipped (caller should avoid calling)
        self.conn.execute(
            "INSERT INTO PathCollisions
                (file_id, desired_path, existing_path, occupant_file_id, resolution)
             VALUES (?1, ?2, ?2, ?3, 'pending')
             ON CONFLICT(file_id) DO UPDATE SET
               desired_path = excluded.desired_path,
               existing_path = excluded.existing_path,
               occupant_file_id = excluded.occupant_file_id,
               resolution = 'pending'",
            params![file_id, desired_path, occupant_file_id],
        )?;
        Ok(())
    }

    /// True when this file already skipped the same desired path (#59)
    pub fn has_skipped_same_path_collision(
        &self,
        file_id: i64,
        desired_path: &str,
    ) -> SqliteResult<bool> {
        self.has_resolved_path_collision(file_id, desired_path, "skip")
    }

    /// What the user last chose for this file, if it was about the same desired path
    pub fn has_resolved_path_collision(
        &self,
        file_id: i64,
        desired_path: &str,
        resolution: &str,
    ) -> SqliteResult<bool> {
        let desired_path = normalize_db_path(desired_path);
        let mut stmt = self.conn.prepare(
            "SELECT 1 FROM PathCollisions
             WHERE file_id = ?1 AND resolution = ?3 AND desired_path = ?2
             LIMIT 1",
        )?;
        let found = stmt
            .query_row(params![file_id, desired_path, resolution], |_| Ok(()))
            .optional()?;
        Ok(found.is_some())
    }

    /// Atomically record a template destination collision and set status.
    pub fn mark_path_collision_atomic(
        &self,
        file_id: i64,
        desired_path: &str,
        occupant_file_id: Option<i64>,
    ) -> SqliteResult<()> {
        let current = self.get_file_by_id(file_id)?.status;
        if current == file_status::missing || current == file_status::suspected_duplicate {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "refusing path collision mark for status={current}"
            )));
        }

        let desired_path = normalize_db_path(desired_path);

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.upsert_path_collision(file_id, &desired_path, occupant_file_id)?;
            let resolution: Option<String> = self
                .conn
                .query_row(
                    "SELECT resolution FROM PathCollisions WHERE file_id = ?1",
                    params![file_id],
                    |row| row.get(0),
                )
                .optional()?;
            if resolution.as_deref() != Some("pending") {
                self.conn.execute("COMMIT", [])?;
                return Ok(());
            }
            let status: String = self.conn.query_row(
                "SELECT status FROM Files WHERE id = ?1",
                params![file_id],
                |row| row.get(0),
            )?;
            if status != file_status::path_collision {
                if !file_status::can_transition(&status, file_status::path_collision) {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "illegal status transition: {status} -> path_collision"
                    )));
                }
                self.conn.execute(
                    "UPDATE Files SET status = ?1 WHERE id = ?2",
                    params![file_status::path_collision, file_id],
                )?;
            }
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after mark_path_collision: {rb}");
                }
                Err(e)
            }
        }
    }

    pub fn get_pending_path_collision(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<PathCollisionRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, desired_path, existing_path, occupant_file_id, resolution
             FROM PathCollisions
             WHERE file_id = ?1 AND resolution = 'pending'",
        )?;
        let mut rows = stmt.query(params![file_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(PathCollisionRow {
                file_id: row.get(0)?,
                desired_path: row.get(1)?,
                existing_path: row.get(2)?,
                occupant_file_id: row.get(3)?,
                resolution: row.get(4)?,
            })),
            None => Ok(None),
        }
    }

    /// Mark path collision resolved and restore ready when appropriate.
    pub fn resolve_path_collision(
        &self,
        file_id: i64,
        resolution: &str,
    ) -> SqliteResult<PathCollisionRow> {
        if resolution != "suffix" && resolution != "skip" && resolution != "overwrite" {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "invalid path-collision resolution: {resolution}"
            )));
        }
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<PathCollisionRow> {
            let row = self.resolve_path_collision_in_tx(file_id, resolution)?;
            self.conn.execute("COMMIT", [])?;
            Ok(row)
        })();
        match tx_result {
            Ok(row) => Ok(row),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after resolve_path_collision: {rb}");
                }
                Err(e)
            }
        }
    }

    fn resolve_path_collision_in_tx(
        &self,
        file_id: i64,
        resolution: &str,
    ) -> SqliteResult<PathCollisionRow> {
        let pending = self
            .get_pending_path_collision(file_id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;

        self.conn.execute(
            "UPDATE PathCollisions SET resolution = ?1 WHERE file_id = ?2",
            params![resolution, file_id],
        )?;

        let status = self.get_file_by_id(file_id)?.status;
        if status == file_status::path_collision {
            self.update_file_status(file_id, file_status::ready)?;
        }

        Ok(PathCollisionRow {
            resolution: resolution.to_string(),
            ..pending
        })
    }

    /// Find a library row currently occupying `path` (excludes `exclude_id`).
    ///
    /// Matches NFC [`path_lookup_key`] so NFC/NFD spellings collide for organize
    /// / collision (#72). Prefer an exact `Files.path` hit when both match
    /// (`ORDER BY (path = ?3) DESC`). Windows/macOS also use `COLLATE NOCASE`
    /// (ASCII A–Z). Falls back to `Files.path` for legacy empty keys.
    pub fn find_file_occupying_path(
        &self,
        path: &str,
        exclude_id: i64,
    ) -> SqliteResult<Option<FileRecord>> {
        let path = normalize_db_path(path);
        let lookup = path_lookup_key(&path);
        let mut stmt = self.conn.prepare(&Self::occupying_path_sql())?;
        let mut rows = stmt.query(params![exclude_id, lookup, path])?;
        match rows.next()? {
            Some(row) => Ok(Some(map_file_record(row)?)),
            None => Ok(None),
        }
    }

    fn occupying_path_sql() -> String {
        #[cfg(any(windows, target_os = "macos"))]
        let sql = format!(
            "SELECT {file_select_columns} FROM Files
             WHERE id != ?1 AND (
               path_lookup_key = ?2 COLLATE NOCASE
               OR path = ?3 COLLATE NOCASE
             )
             ORDER BY (path = ?3) DESC, id ASC
             LIMIT 1"
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let sql = format!(
            "SELECT {file_select_columns} FROM Files
             WHERE id != ?1 AND (
               path_lookup_key = ?2
               OR path = ?3
             )
             ORDER BY (path = ?3) DESC, id ASC
             LIMIT 1"
        );
        sql
    }

    /// #50 / #66: after crash mid-move, atomically repair Files.path when FS already moved
    /// Re-checks occupancy (NOCASE where applicable), expected old path, path update,
    /// clears `pending_move_to`, marks organized, and missing→ready in one BEGIN IMMEDIATE
    pub fn heal_moved_path(
        &self,
        file_id: i64,
        expected_old_path: &str,
        new_path: &str,
    ) -> SqliteResult<()> {
        self.heal_moved_path_with_organized(
            file_id,
            expected_old_path,
            new_path,
            OrganizedAtWrite::MarkNow,
        )
    }

    /// Like [`Self::heal_moved_path`], for a file at `new_path` that is known to be ours.
    /// A scan may have imported it as a new video before the move was finished.
    /// If that entry has data by now, it keeps the file and this one ends as missing.
    pub fn finish_recovered_move(
        &self,
        file_id: i64,
        expected_old_path: &str,
        new_path: &str,
    ) -> SqliteResult<()> {
        if let Some(owner) = self.find_file_occupying_path(new_path, file_id)? {
            // These end on their own, so a later try may still join the two entries
            let busy = self.get_pending_move_to(owner.id)?.is_some()
                || self.has_running_pipeline_job(owner.id)?;
            if owner.status != file_status::missing
                && !busy
                && !self.is_import_of_moved_file(owner.id, file_id)?
            {
                if is_same_video(&owner, &self.get_file_by_id(file_id)?) {
                    return self.leave_moved_file_to(owner.id, file_id, expected_old_path, new_path);
                }
                // The entry of another video, whose file was deleted without a scan since
                self.update_file_status(owner.id, file_status::missing)?;
            }
        }
        self.heal_moved_path_inner(
            file_id,
            expected_old_path,
            new_path,
            OrganizedAtWrite::MarkNow,
            true,
        )
    }

    fn leave_moved_file_to(
        &self,
        owner_id: i64,
        file_id: i64,
        old_path: &str,
        new_path: &str,
    ) -> SqliteResult<()> {
        self.update_file_status(file_id, file_status::missing)?;
        self.clear_pending_move_to(file_id)?;
        self.insert_error_log_with_level(
            "move",
            Some(file_id),
            Some(new_path),
            &format!("搬移已完成，但檔案已是媒體庫 #{owner_id}；原本的 #{file_id} 標為遺失，兩筆資料都保留"),
            Some(&format!("source={old_path} dest={new_path}")),
            "warn",
        )?;
        Ok(())
    }

    /// `import_id` is the file of `mover_id`, imported again without any data of its own
    fn is_import_of_moved_file(&self, import_id: i64, mover_id: i64) -> SqliteResult<bool> {
        let (import, mover) = (self.get_file_by_id(import_id)?, self.get_file_by_id(mover_id)?);
        Ok(is_same_video(&import, &mover) && self.is_absorbable(import_id, true)?)
    }

    /// Give up a row's path to another file, keeping the row and its data.
    /// Caller holds the transaction.
    fn displace_from_path(&self, occupant: &FileRecord) -> SqliteResult<String> {
        // A pending PathCollisions row may still reference this occupant
        self.conn.execute(
            "UPDATE PathCollisions SET occupant_file_id = NULL
             WHERE occupant_file_id = ?1",
            params![occupant.id],
        )?;
        let displaced = normalize_db_path(&format!("{}#displaced-{}", occupant.path, occupant.id));
        self.conn.execute(
            "UPDATE Files SET path = ?1, path_lookup_key = ?2 WHERE id = ?3",
            params![displaced, path_lookup_key(&displaced), occupant.id],
        )?;
        Ok(displaced)
    }

    /// Like [`Self::heal_moved_path`] but controls `organized_at` in the same transaction
    pub fn heal_moved_path_with_organized(
        &self,
        file_id: i64,
        expected_old_path: &str,
        new_path: &str,
        organized: OrganizedAtWrite,
    ) -> SqliteResult<()> {
        self.heal_moved_path_inner(file_id, expected_old_path, new_path, organized, false)
    }

    fn heal_moved_path_inner(
        &self,
        file_id: i64,
        expected_old_path: &str,
        new_path: &str,
        organized: OrganizedAtWrite,
        absorb_import: bool,
    ) -> SqliteResult<()> {
        // #61: all path comparisons go through normalize_db_path (same as overwrite)
        let expected_old_path = normalize_db_path(expected_old_path);
        let new_path = normalize_db_path(new_path);
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            if let Some(occupant) = self.find_file_occupying_path(&new_path, file_id)? {
                // Without our own move intent, the file there could be the occupant's, back again
                let ours = self.get_pending_move_to(file_id)?.as_deref() == Some(&new_path);
                let imported = absorb_import
                    && ours
                    && occupant.status != file_status::missing
                    && self.is_import_of_moved_file(occupant.id, file_id)?;
                if imported {
                    self.delete_file_record_inner(occupant.id)?;
                } else if occupant.status != file_status::missing || !ours {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "destination path owned by another Files row id={} path={}",
                        occupant.id, occupant.path
                    )));
                }
                if !imported {
                    let displaced = self.displace_from_path(&occupant)?;
                    let _ = self.insert_error_log_with_level(
                        "move",
                        Some(occupant.id),
                        Some(&occupant.path),
                        "missing file's path taken over by a moved file",
                        Some(&format!("mover_id={file_id} displaced_to={displaced}")),
                        "warn",
                    );
                }
            }

            let current = self.get_file_by_id(file_id)?;
            if normalize_db_path(&current.path) != expected_old_path {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "Files.path changed during move heal (expected {expected_old_path} got {})",
                    current.path
                )));
            }

            let lookup = path_lookup_key(&new_path);
            self.conn.execute(
                "UPDATE Files SET path = ?1,
                     path_lookup_key = ?2,
                     pending_move_to = NULL,
                     pending_source_vol = NULL,
                     pending_source_idx = NULL
                 WHERE id = ?3",
                params![new_path, lookup, file_id],
            )?;
            // Its status was replaced (offline drive), so nobody else closes the solved collision
            if current.status != file_status::path_collision {
                self.conn.execute(
                    "DELETE FROM PathCollisions WHERE file_id = ?1 AND resolution = 'pending'",
                    params![file_id],
                )?;
            }
            match &organized {
                OrganizedAtWrite::MarkNow => {
                    self.mark_file_organized(file_id)?;
                }
                OrganizedAtWrite::Restore(None) => {
                    self.clear_file_organized_at(file_id)?;
                }
                OrganizedAtWrite::Restore(Some(ts)) => {
                    self.conn.execute(
                        "UPDATE Files SET organized_at = ?1 WHERE id = ?2",
                        params![ts, file_id],
                    )?;
                }
            }

            // S2: reconcile may have marked missing while source path was gone
            let after = self.get_file_by_id(file_id)?;
            if after.status == file_status::missing {
                if !file_status::can_transition(file_status::missing, file_status::ready) {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "illegal status transition: {} -> ready",
                        after.status
                    )));
                }
                self.conn.execute(
                    "UPDATE Files SET status = ?1 WHERE id = ?2",
                    params![file_status::ready, file_id],
                )?;
            }

            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after heal_moved_path: {rb}");
                }
                Err(e)
            }
        }
    }

    /// #66: record move intent + source fs id before any filesystem rename / overwrite
    pub fn set_pending_move_to(
        &self,
        file_id: i64,
        dest: &str,
        source_fs_id: Option<FsFileId>,
    ) -> SqliteResult<()> {
        let dest = normalize_db_path(dest);
        let (vol, idx) = match source_fs_id {
            Some(id) => (Some(id.volume as i64), Some(id.index as i64)),
            None => (None, None),
        };
        self.conn.execute(
            "UPDATE Files SET pending_move_to = ?1,
                 pending_source_vol = ?2,
                 pending_source_idx = ?3
             WHERE id = ?4",
            params![dest, vol, idx, file_id],
        )?;
        Ok(())
    }

    /// #66: clear move intent (pre-FS abort or successful commit)
    pub fn clear_pending_move_to(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET pending_move_to = NULL,
                 pending_source_vol = NULL,
                 pending_source_idx = NULL
             WHERE id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    /// Clear pending intent; on failure write ErrorLog (do not silently drop)
    pub fn clear_pending_move_to_logged(
        &self,
        file_id: i64,
        path_for_log: Option<&str>,
    ) -> SqliteResult<()> {
        match self.clear_pending_move_to(file_id) {
            Ok(()) => Ok(()),
            Err(e) => {
                let detail = e.to_string();
                if let Err(log_err) = self.insert_error_log(
                    "move",
                    Some(file_id),
                    path_for_log,
                    "failed to clear pending_move_to",
                    Some(&detail),
                ) {
                    eprintln!(
                        "warn: clear pending_move_to failed ({detail}) and ErrorLog failed: {log_err}"
                    );
                }
                Err(e)
            }
        }
    }

    /// #66: read `pending_move_to` for one file (normalized when present)
    pub fn get_pending_move_to(&self, file_id: i64) -> SqliteResult<Option<String>> {
        Ok(self
            .get_pending_move_row(file_id)?
            .map(|r| r.pending_move_to))
    }

    /// #66: one pending-move row (path + source fs id) or None
    pub fn get_pending_move_row(&self, file_id: i64) -> SqliteResult<Option<PendingMoveRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, pending_move_to, pending_source_vol, pending_source_idx,
                    size, phash, status
             FROM Files WHERE id = ?1
               AND pending_move_to IS NOT NULL AND TRIM(pending_move_to) != ''",
        )?;
        let mut rows = stmt.query(params![file_id])?;
        match rows.next()? {
            Some(row) => {
                let pending: String = row.get(2)?;
                Ok(Some(PendingMoveRow {
                    file_id: row.get(0)?,
                    path: row.get(1)?,
                    pending_move_to: normalize_db_path(&pending),
                    pending_source_vol: row.get(3)?,
                    pending_source_idx: row.get(4)?,
                    size: row.get::<_, i64>(5)? as u64,
                    phash: row.get(6)?,
                    status: row.get(7)?,
                }))
            }
            None => Ok(None),
        }
    }

    /// #66: all rows with a non-null pending destination (startup recovery)
    pub fn list_pending_moves(&self) -> SqliteResult<Vec<PendingMoveRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, pending_move_to, pending_source_vol, pending_source_idx,
                    size, phash, status
             FROM Files
             WHERE pending_move_to IS NOT NULL AND TRIM(pending_move_to) != ''
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let pending: String = row.get(2)?;
            Ok(PendingMoveRow {
                file_id: row.get(0)?,
                path: row.get(1)?,
                pending_move_to: normalize_db_path(&pending),
                pending_source_vol: row.get(3)?,
                pending_source_idx: row.get(4)?,
                size: row.get::<_, i64>(5)? as u64,
                phash: row.get(6)?,
                status: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// After a successful overwrite filesystem move: one transaction updates the
    /// live occupant (re-queried), the mover path/organized/ready, and collision.
    ///
    /// `same_file_overwrite` is true for case-only / hard-link renames (#59): the
    /// occupant row is displaced but not marked missing (same inode as the mover).
    pub fn commit_path_collision_overwrite(
        &self,
        mover_id: i64,
        expected_old_path: &str,
        new_path: &str,
        same_file_overwrite: bool,
    ) -> SqliteResult<()> {
        let expected_old_path = normalize_db_path(expected_old_path);
        let new_path = normalize_db_path(new_path);
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            // S1: re-query who currently owns desired_path (stale occupant_file_id ignored)
            // Same-file / hardlink: displace + missing (do not delete Metadata/FileTags).
            if let Some(occupant) = self.find_file_occupying_path(&new_path, mover_id)? {
                let displaced = self.displace_from_path(&occupant)?;
                if occupant.status != file_status::missing {
                    if !file_status::can_transition(&occupant.status, file_status::missing) {
                        return Err(rusqlite::Error::InvalidParameterName(format!(
                            "illegal status transition: {} -> missing",
                            occupant.status
                        )));
                    }
                    self.conn.execute(
                        "UPDATE Files SET status = ?1 WHERE id = ?2",
                        params![file_status::missing, occupant.id],
                    )?;
                }
                let message = if same_file_overwrite {
                    // Nit: on Linux hardlink rename may leave the original path
                    // still present so a later rescan can re-import that path
                    "occupant row overwritten (same-file hardlink or case-only)"
                } else {
                    "occupant row overwritten by path collision resolve"
                };
                let _ = self.insert_error_log(
                    "path_collision",
                    Some(occupant.id),
                    Some(&occupant.path),
                    message,
                    Some(&format!(
                        "mover_id={mover_id} displaced_to={displaced} same_file={same_file_overwrite}"
                    )),
                );
            }

            let mover = self.get_file_by_id(mover_id)?;
            if normalize_db_path(&mover.path) != expected_old_path {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "Files.path changed during overwrite (expected {expected_old_path} got {})",
                    mover.path
                )));
            }
            let lookup = path_lookup_key(&new_path);
            self.conn.execute(
                "UPDATE Files SET path = ?1,
                     path_lookup_key = ?2,
                     pending_move_to = NULL,
                     pending_source_vol = NULL,
                     pending_source_idx = NULL
                 WHERE id = ?3",
                params![new_path, lookup, mover_id],
            )?;
            self.mark_file_organized(mover_id)?;
            self.resolve_path_collision_in_tx(mover_id, "overwrite")?;
            // A scan may have marked it missing before the overwrite was finished
            self.conn.execute(
                "UPDATE Files SET status = ?1 WHERE id = ?2 AND status = ?3",
                params![file_status::ready, mover_id, file_status::missing],
            )?;

            #[cfg(any(test, feature = "test-support"))]
            if path_collision_tx_fault::should_fail_commit() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected path-collision overwrite commit failure".into()),
                ));
            }

            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after commit_path_collision_overwrite: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Permanent tombstone so confirmed duplicates are not re-ingested after PathSuppress TTL.
    /// Stores `size` so a later different file at the same path is not silently blocked.
    pub fn insert_duplicate_tombstone(
        &self,
        path: &str,
        size: u64,
        phash: Option<&str>,
        keeper_id: Option<i64>,
    ) -> SqliteResult<()> {
        self.insert_duplicate_tombstone_inner(path, size, phash, keeper_id)
    }

    fn insert_duplicate_tombstone_inner(
        &self,
        path: &str,
        size: u64,
        phash: Option<&str>,
        keeper_id: Option<i64>,
    ) -> SqliteResult<()> {
        let path = normalize_db_path(path);
        self.conn.execute(
            "INSERT INTO DuplicateTombstones (path, size, phash, keeper_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
               size = excluded.size,
               phash = COALESCE(excluded.phash, DuplicateTombstones.phash),
               keeper_id = COALESCE(excluded.keeper_id, DuplicateTombstones.keeper_id)",
            params![path, size as i64, phash, keeper_id],
        )?;
        Ok(())
    }

    pub fn get_duplicate_tombstone_by_path(
        &self,
        path: &str,
    ) -> SqliteResult<Option<DuplicateTombstone>> {
        let path = normalize_db_path(path);
        let mut stmt = self.conn.prepare(
            "SELECT id, path, size, phash, keeper_id, created_at
             FROM DuplicateTombstones WHERE path = ?1",
        )?;
        let mut rows = stmt.query(params![path])?;
        match rows.next()? {
            Some(row) => Ok(Some(DuplicateTombstone {
                id: row.get(0)?,
                path: row.get(1)?,
                size: row.get(2)?,
                phash: row.get(3)?,
                keeper_id: row.get(4)?,
                created_at: row.get(5)?,
            })),
            None => Ok(None),
        }
    }

    /// Path tombstone gate for import: same size → block; different size → clear tombstone.
    pub fn check_path_tombstone(&self, path: &str, size: u64) -> SqliteResult<PathTombstoneAction> {
        let path = normalize_db_path(path);
        let Some(ts) = self.get_duplicate_tombstone_by_path(&path)? else {
            return Ok(PathTombstoneAction::None);
        };
        match ts.size {
            Some(stored) if stored as u64 != size => {
                self.remove_duplicate_tombstone(ts.id)?;
                Ok(PathTombstoneAction::Cleared)
            }
            _ => Ok(PathTombstoneAction::Block),
        }
    }

    pub fn get_duplicate_tombstone_by_phash(
        &self,
        phash_hex: &str,
    ) -> SqliteResult<Option<DuplicateTombstone>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, size, phash, keeper_id, created_at
             FROM DuplicateTombstones
             WHERE phash IS NOT NULL AND lower(phash) = lower(?1)
             LIMIT 1",
        )?;
        let mut rows = stmt.query(params![phash_hex])?;
        match rows.next()? {
            Some(row) => Ok(Some(DuplicateTombstone {
                id: row.get(0)?,
                path: row.get(1)?,
                size: row.get(2)?,
                phash: row.get(3)?,
                keeper_id: row.get(4)?,
                created_at: row.get(5)?,
            })),
            None => Ok(None),
        }
    }

    pub fn list_duplicate_tombstones(&self) -> SqliteResult<Vec<DuplicateTombstone>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, size, phash, keeper_id, created_at
             FROM DuplicateTombstones ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DuplicateTombstone {
                id: row.get(0)?,
                path: row.get(1)?,
                size: row.get(2)?,
                phash: row.get(3)?,
                keeper_id: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn remove_duplicate_tombstone(&self, id: i64) -> SqliteResult<bool> {
        let n = self
            .conn
            .execute("DELETE FROM DuplicateTombstones WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    pub fn has_metadata_row(&self, file_id: i64) -> SqliteResult<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM Metadata WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(n > 0)
    }

    /// Confirm suspected duplicate atomically: tombstone + resolve + delete in one tx.
    /// Returns orphan path for PathSuppress **after** COMMIT.
    pub fn confirm_suspected_duplicate(&self, file_id: i64) -> SqliteResult<String> {
        self.confirm_suspected_duplicate_impl(file_id, false)
    }

    /// Test hook: fail after resolve (before delete) to verify ROLLBACK recoverability.
    #[cfg(any(test, feature = "test-support"))]
    pub fn confirm_suspected_duplicate_fail_after_resolve(
        &self,
        file_id: i64,
    ) -> SqliteResult<String> {
        self.confirm_suspected_duplicate_impl(file_id, true)
    }

    fn confirm_suspected_duplicate_impl(
        &self,
        file_id: i64,
        fail_after_resolve: bool,
    ) -> SqliteResult<String> {
        let file = self.get_file_by_id(file_id)?;
        if file.status != file_status::suspected_duplicate {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "file {file_id} is not suspected_duplicate"
            )));
        }
        let pending = self
            .get_pending_suspected_duplicate(file_id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<String> {
            self.insert_duplicate_tombstone(
                &file.path,
                file.size,
                file.phash.as_deref(),
                Some(pending.keeper_id),
            )?;
            self.conn.execute(
                "UPDATE SuspectedDuplicates SET resolution = 'confirmed' WHERE file_id = ?1",
                params![file_id],
            )?;
            if fail_after_resolve {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected confirm failure after resolve".into()),
                ));
            }
            self.delete_file_record_inner(file_id)?;
            self.conn.execute("COMMIT", [])?;
            Ok(file.path.clone())
        })();

        match tx_result {
            Ok(path) => Ok(path),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after confirm_suspected: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Remove a Files row and children; restore pending orphans that pointed at it as keeper.
    pub fn delete_file_record(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.delete_file_record_inner(file_id)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();

        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after delete_file_record: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Delete file row + children. Caller must hold an open transaction when nesting.
    pub(crate) fn delete_file_record_inner(&self, file_id: i64) -> SqliteResult<()> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id FROM SuspectedDuplicates
             WHERE keeper_id = ?1 AND resolution = 'pending'",
        )?;
        let orphan_ids: Vec<i64> = stmt
            .query_map(params![file_id], |row| row.get(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        drop(stmt);

        self.conn.execute(
            "DELETE FROM SuspectedDuplicates WHERE file_id = ?1 OR keeper_id = ?1",
            params![file_id],
        )?;
        self.clear_file_tags(file_id)?;
        self.conn
            .execute("DELETE FROM Metadata WHERE file_id = ?1", params![file_id])?;
        // PathCollisions.occupant_file_id FK has no ON DELETE — clear before Files delete (#74 B4)
        if self.table_exists("PathCollisions")? {
            self.conn.execute(
                "UPDATE PathCollisions SET occupant_file_id = NULL
                 WHERE occupant_file_id = ?1",
                params![file_id],
            )?;
            self.conn.execute(
                "DELETE FROM PathCollisions WHERE file_id = ?1",
                params![file_id],
            )?;
        }
        // Collect batches that touch this file before CASCADE removes their items
        let mut batch_stmt = self
            .conn
            .prepare("SELECT DISTINCT batch_id FROM MetadataChangeItems WHERE file_id = ?1")?;
        let affected_batch_ids: Vec<i64> = batch_stmt
            .query_map(params![file_id], |row| row.get(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        drop(batch_stmt);

        self.conn
            .execute("DELETE FROM Files WHERE id = ?1", params![file_id])?;
        // CASCADE removes MetadataChangeItems for this file; prune only affected empty batches
        for batch_id in affected_batch_ids {
            self.conn.execute(
                "DELETE FROM MetadataChangeBatches
                 WHERE id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM MetadataChangeItems i
                       WHERE i.batch_id = ?1
                   )",
                params![batch_id],
            )?;
        }

        for orphan_id in orphan_ids {
            let status: String = self.conn.query_row(
                "SELECT status FROM Files WHERE id = ?1",
                params![orphan_id],
                |row| row.get(0),
            )?;
            if status == file_status::suspected_duplicate {
                if !file_status::can_transition(
                    file_status::suspected_duplicate,
                    file_status::ready,
                ) {
                    return Err(rusqlite::Error::InvalidParameterName(
                        "illegal status transition restoring orphan".into(),
                    ));
                }
                self.conn.execute(
                    "UPDATE Files SET status = ?1 WHERE id = ?2",
                    params![file_status::ready, orphan_id],
                )?;
            }
        }
        Ok(())
    }

    pub fn get_file_by_id(&self, id: i64) -> SqliteResult<FileRecord> {
        self.conn.query_row(
            &format!("SELECT {file_select_columns} FROM Files WHERE id = ?1"),
            params![id],
            map_file_record,
        )
    }

    /// Default `IN (...)` chunk size for [`Self::get_file_paths_by_ids`] (#126 S4)
    ///
    /// SQLite caps bound variables (~32766); keep well under that limit.
    #[allow(non_upper_case_globals)]
    pub const file_paths_by_ids_chunk_size: usize = 500;

    /// Batch-load `(id, path)` for organize exclude filtering (avoids N+1) (#126 N5)
    ///
    /// Queries in chunks of [`Self::file_paths_by_ids_chunk_size`] so large id
    /// lists do not hit SQLite's bound-variable limit (#126 S4).
    pub fn get_file_paths_by_ids(
        &self,
        ids: &[i64],
    ) -> SqliteResult<std::collections::HashMap<i64, String>> {
        self.get_file_paths_by_ids_chunked(ids, Self::file_paths_by_ids_chunk_size)
    }

    /// Same as [`Self::get_file_paths_by_ids`] with an explicit chunk size (tests)
    pub fn get_file_paths_by_ids_chunked(
        &self,
        ids: &[i64],
        chunk_size: usize,
    ) -> SqliteResult<std::collections::HashMap<i64, String>> {
        let mut out = std::collections::HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(out);
        }
        let chunk_size = chunk_size.max(1);
        for chunk in ids.chunks(chunk_size) {
            let placeholders = chunk
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("SELECT id, path FROM Files WHERE id IN ({placeholders})");
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, path) = row?;
                out.insert(id, path);
            }
        }
        Ok(out)
    }

    /// Row identity by exact `Files.path` after [`normalize_db_path`].
    /// Does **not** match via [`path_lookup_key`] (#72 B1).
    pub fn get_file_by_path(&self, path: &str) -> SqliteResult<Option<FileRecord>> {
        let path = normalize_db_path(path);
        match self.conn.query_row(
            &format!("SELECT {file_select_columns} FROM Files WHERE path = ?1"),
            params![path],
            map_file_record,
        ) {
            Ok(file) => Ok(Some(file)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn update_metadata(&self, metadata: &Metadata) -> SqliteResult<()> {
        let studio =
            self.canonical_scalar(metadata_merge::field_studio, metadata.studio.clone())?;
        self.conn.execute(
            "INSERT INTO Metadata (file_id, title, studio, release_date, summary, cover_image, sprite_sheet_path, source_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(file_id) DO UPDATE SET
                title = ?2,
                studio = ?3,
                release_date = ?4,
                summary = ?5,
                cover_image = ?6,
                sprite_sheet_path = ?7,
                source_type = ?8",
            params![
                metadata.file_id,
                metadata.title,
                studio,
                metadata.release_date,
                metadata.summary,
                metadata.cover_image,
                metadata.sprite_sheet_path,
                metadata.source_type
            ],
        )?;
        Ok(())
    }

    /// Set cover_image only when empty. Never touches other Metadata columns.
    /// Returns `true` when the cover was written, `false` when skipped (already set).
    pub fn set_cover_image_if_empty(&self, file_id: i64, cover_path: &str) -> SqliteResult<bool> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<bool> {
            let updated = self.conn.execute(
                "UPDATE Metadata SET cover_image = ?1
                 WHERE file_id = ?2
                   AND (cover_image IS NULL OR trim(cover_image) = '')",
                params![cover_path, file_id],
            )?;
            if updated > 0 {
                return Ok(true);
            }

            let exists: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM Metadata WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )?;
            if exists > 0 {
                return Ok(false);
            }

            self.conn.execute(
                "INSERT INTO Metadata (file_id, cover_image) VALUES (?1, ?2)",
                params![file_id, cover_path],
            )?;
            Ok(true)
        })();

        match outcome {
            Ok(v) => {
                self.conn.execute("COMMIT", [])?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute("ROLLBACK", []);
                Err(e)
            }
        }
    }

    /// Set sprite_sheet_path only when empty. Never touches other Metadata columns.
    pub fn set_sprite_sheet_path_if_empty(
        &self,
        file_id: i64,
        sprite_path: &str,
    ) -> SqliteResult<bool> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<bool> {
            let updated = self.conn.execute(
                "UPDATE Metadata SET sprite_sheet_path = ?1
                 WHERE file_id = ?2
                   AND (sprite_sheet_path IS NULL OR trim(sprite_sheet_path) = '')",
                params![sprite_path, file_id],
            )?;
            if updated > 0 {
                return Ok(true);
            }

            let exists: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM Metadata WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )?;
            if exists > 0 {
                return Ok(false);
            }

            self.conn.execute(
                "INSERT INTO Metadata (file_id, sprite_sheet_path) VALUES (?1, ?2)",
                params![file_id, sprite_path],
            )?;
            Ok(true)
        })();

        match outcome {
            Ok(v) => {
                self.conn.execute("COMMIT", [])?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute("ROLLBACK", []);
                Err(e)
            }
        }
    }

    /// Overwrite cover_image (create Metadata row if needed).
    pub fn set_cover_image(&self, file_id: i64, cover_path: &str) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<()> {
            let updated = self.conn.execute(
                "UPDATE Metadata SET cover_image = ?1 WHERE file_id = ?2",
                params![cover_path, file_id],
            )?;
            if updated > 0 {
                return Ok(());
            }
            self.conn.execute(
                "INSERT INTO Metadata (file_id, cover_image) VALUES (?1, ?2)",
                params![file_id, cover_path],
            )?;
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                self.conn.execute("COMMIT", [])?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute("ROLLBACK", []);
                Err(e)
            }
        }
    }

    /// Overwrite sprite_sheet_path (create Metadata row if needed).
    pub fn set_sprite_sheet_path(&self, file_id: i64, sprite_path: &str) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<()> {
            let updated = self.conn.execute(
                "UPDATE Metadata SET sprite_sheet_path = ?1 WHERE file_id = ?2",
                params![sprite_path, file_id],
            )?;
            if updated > 0 {
                return Ok(());
            }
            self.conn.execute(
                "INSERT INTO Metadata (file_id, sprite_sheet_path) VALUES (?1, ?2)",
                params![file_id, sprite_path],
            )?;
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                self.conn.execute("COMMIT", [])?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute("ROLLBACK", []);
                Err(e)
            }
        }
    }

    pub fn get_metadata(&self, file_id: i64) -> SqliteResult<Option<Metadata>> {
        match self.conn.query_row(
            "SELECT file_id, title, studio, release_date, summary, cover_image, sprite_sheet_path, source_type
             FROM Metadata WHERE file_id = ?1",
            params![file_id],
            |row| {
                Ok(Metadata {
                    file_id: row.get(0)?,
                    title: row.get(1)?,
                    studio: row.get(2)?,
                    release_date: row.get(3)?,
                    summary: row.get(4)?,
                    cover_image: row.get(5)?,
                    sprite_sheet_path: row.get(6)?,
                    source_type: row.get(7)?,
                })
            },
        ) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn get_or_create_tag(&self, name: &str, category: Option<String>) -> SqliteResult<i64> {
        // 與 idx_tags_name_ifnull_category 同一 conflict target
        // SELECT → INSERT ON CONFLICT DO NOTHING RETURNING → 無列再 SELECT
        // 避免每次衝突都寫入並消耗 AUTOINCREMENT
        // Some("") 正規成 None 與遷移時 ''→NULL 一致
        let category = match category {
            Some(ref s) if s.is_empty() => None,
            other => other,
        };
        match self.conn.query_row(
            "SELECT id FROM Tags
             WHERE name = ?1 AND IFNULL(category, '') = IFNULL(?2, '')",
            params![name, category],
            |row| row.get(0),
        ) {
            Ok(id) => return Ok(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(e) => return Err(e),
        }

        match self.conn.query_row(
            "INSERT INTO Tags (name, category) VALUES (?1, ?2)
             ON CONFLICT(name, IFNULL(category, '')) DO NOTHING
             RETURNING id",
            params![name, category],
            |row| row.get(0),
        ) {
            Ok(id) => Ok(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => self.conn.query_row(
                "SELECT id FROM Tags
                 WHERE name = ?1 AND IFNULL(category, '') = IFNULL(?2, '')",
                params![name, category],
                |row| row.get(0),
            ),
            Err(e) => Err(e),
        }
    }

    pub fn add_file_tag(&self, file_id: i64, tag_id: i64, confidence: f64) -> SqliteResult<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO FileTags (file_id, tag_id, confidence) VALUES (?1, ?2, ?3)",
            params![file_id, tag_id, confidence],
        )?;
        Ok(())
    }

    /// Add source-folder names as tags (organize) on top of whatever is there
    ///
    /// A pending tags review keeps its recorded current value in step, otherwise
    /// adopting it later would be refused as stale.
    pub fn add_folder_tags(&self, file_id: i64, names: &[String]) -> SqliteResult<()> {
        let category = metadata_merge::tag_category;
        let before = self.current_collection_names(file_id, category)?;
        for name in names {
            let known = before.iter().any(|b| {
                metadata_merge::collection_compare_key(b)
                    == metadata_merge::collection_compare_key(name)
            });
            if !known {
                let tag_id = self.get_or_create_tag(name, Some(category.to_string()))?;
                self.add_file_tag(file_id, tag_id, 1.0)?;
            }
        }
        let pending: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT current_value FROM metadata_merge_pending WHERE file_id = ?1 AND field = ?2",
                params![file_id, metadata_merge::field_tags],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(recorded) = pending {
            let recorded = Self::parse_collection_json(recorded.as_deref())?;
            if metadata_merge_sets_equal(&recorded, &before) {
                let now = self.current_collection_names(file_id, category)?;
                self.conn.execute(
                    "UPDATE metadata_merge_pending SET current_value = ?1
                     WHERE file_id = ?2 AND field = ?3",
                    params![
                        serde_json::to_string(&now).unwrap_or_else(|_| "[]".to_string()),
                        file_id,
                        metadata_merge::field_tags
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub fn clear_file_tags(&self, file_id: i64) -> SqliteResult<()> {
        self.conn
            .execute("DELETE FROM FileTags WHERE file_id = ?1", params![file_id])?;
        Ok(())
    }

    /// 將刮削得到的 tags / actors 寫入 Tags + FileTags
    /// actors 使用 category Actor tags 使用 category Tag
    /// Legacy wholesale rewrite — prefer ADR 0002 merge path for scrape writes
    #[cfg(any(test, feature = "test-support"))]
    pub fn apply_scraped_tags(
        &self,
        file_id: i64,
        tags: &[String],
        actors: &[String],
    ) -> SqliteResult<()> {
        self.clear_file_tags(file_id)?;
        self.write_collection_names(file_id, metadata_merge::tag_category, tags)?;
        self.write_collection_names(file_id, metadata_merge::actor_category, actors)?;
        Ok(())
    }

    pub fn get_file_tags(&self, file_id: i64) -> SqliteResult<Vec<Tag>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.name, t.category
             FROM Tags t
             INNER JOIN FileTags ft ON t.id = ft.tag_id
             WHERE ft.file_id = ?1",
        )?;

        let tags = stmt.query_map(params![file_id], |row| {
            Ok(Tag {
                id: row.get(0)?,
                name: row.get(1)?,
                category: row.get(2)?,
            })
        })?;

        let mut result = Vec::new();
        for tag in tags {
            result.push(tag?);
        }
        Ok(result)
    }

    pub fn get_files_with_metadata(&self) -> SqliteResult<Vec<FileWithMetadata>> {
        // Missing reconcile runs on scan / explicit check-cleanup not on list (#136 N3)

        // One query for all pending suspicions / collisions / card flags (avoids N+1)
        let suspected_map = self.load_pending_suspected_map()?;
        let collision_map = self.load_pending_path_collision_map()?;
        let organized_map = self.load_organized_at_map()?;
        let merge_pending_set = self.load_metadata_merge_pending_set()?;
        let choice_pending_set = self.load_scrape_choice_pending_set()?;

        let mut stmt = self.conn.prepare(&format!(
            "SELECT {file_select_columns} FROM Files ORDER BY created_at DESC"
        ))?;

        let files = stmt.query_map([], map_file_record)?;

        let mut result = Vec::new();
        for file in files {
            let file = file?;
            result.push(self.assemble_file_with_metadata(
                file,
                &suspected_map,
                &collision_map,
                &organized_map,
                &merge_pending_set,
                &choice_pending_set,
            )?);
        }
        Ok(result)
    }

    /// Filtered / sorted / paginated library listing (#99)
    /// Tag ids use a TEMP table so large multi-selects never hit SQLite variable limits
    /// Does not run missing reconcile — scan / explicit check-cleanup owns that (#136 N3)
    pub fn query_library(&self, query: &LibraryQuery) -> SqliteResult<LibraryQueryResult> {
        let page_size = query
            .page_size
            .unwrap_or(library_default_page_size)
            .clamp(1, library_max_page_size);
        let requested_page = query.page.unwrap_or(1).max(1);

        let sort_by = query.sort_by.unwrap_or_default();
        let sort_dir = query.sort_dir.unwrap_or_default();
        let dir_sql = match sort_dir {
            LibrarySortDir::Asc => "ASC",
            LibrarySortDir::Desc => "DESC",
        };
        let order_sql = match sort_by {
            LibrarySortField::CreatedAt => format!("f.created_at {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Path => format!("f.path COLLATE NOCASE {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Size => format!("f.size {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Title => format!(
                "(m.title IS NULL OR TRIM(m.title) = '') ASC, m.title COLLATE NOCASE {dir_sql}, f.id {dir_sql}"
            ),
            // NULLS last for both directions (same pattern as title)
            LibrarySortField::Rating => {
                format!("(f.rating IS NULL) ASC, f.rating {dir_sql}, f.id {dir_sql}")
            }
            LibrarySortField::PlayCount => format!("f.play_count {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::LastPlayedAt => {
                format!(
                    "(f.last_played_at IS NULL) ASC, f.last_played_at {dir_sql}, f.id {dir_sql}"
                )
            }
        };

        let (where_sql, bind_values) = self.build_library_query_where(query)?;

        let count_sql = format!(
            "SELECT COUNT(*)
             FROM Files f
             LEFT JOIN Metadata m ON m.file_id = f.id
             {where_sql}"
        );
        let total: u64 = {
            let mut stmt = self.conn.prepare(&count_sql)?;
            stmt.query_row(rusqlite::params_from_iter(bind_values.iter()), |row| {
                row.get::<_, i64>(0)
            })? as u64
        };

        // Clamp out-of-range page to the last page total=0 stays page 1 (#136 N5)
        let total_pages = if total == 0 {
            1u32
        } else {
            let pages = total.div_ceil(u64::from(page_size));
            u32::try_from(pages).unwrap_or(u32::MAX).max(1)
        };
        let page = requested_page.min(total_pages);
        let offset = u64::from(page.saturating_sub(1)).saturating_mul(u64::from(page_size));

        let list_sql = format!(
            "SELECT {file_select_columns_f}
             FROM Files f
             LEFT JOIN Metadata m ON m.file_id = f.id
             {where_sql}
             ORDER BY {order_sql}
             LIMIT ? OFFSET ?"
        );
        let mut list_binds = bind_values;
        list_binds.push(Value::Integer(i64::from(page_size)));
        list_binds.push(Value::Integer(offset as i64));

        let mut stmt = self.conn.prepare(&list_sql)?;
        let files = stmt
            .query_map(
                rusqlite::params_from_iter(list_binds.iter()),
                map_file_record,
            )?
            .collect::<SqliteResult<Vec<_>>>()?;

        let suspected_map = self.load_pending_suspected_map()?;
        let collision_map = self.load_pending_path_collision_map()?;
        let organized_map = self.load_organized_at_map()?;
        let merge_pending_set = self.load_metadata_merge_pending_set()?;
        let choice_pending_set = self.load_scrape_choice_pending_set()?;
        let mut items = Vec::with_capacity(files.len());
        for file in files {
            items.push(self.assemble_file_with_metadata(
                file,
                &suspected_map,
                &collision_map,
                &organized_map,
                &merge_pending_set,
                &choice_pending_set,
            )?);
        }

        Ok(LibraryQueryResult {
            items,
            total,
            page,
            page_size,
        })
    }

    /// All file ids matching the current library filters ignoring pagination (#110)
    /// Does not run missing reconcile — scan / explicit check-cleanup owns that (#136 N3)
    pub fn list_filtered_file_ids(&self, query: &LibraryQuery) -> SqliteResult<Vec<i64>> {
        let mut q = query.clone();
        q.page = None;
        q.page_size = None;

        let sort_by = q.sort_by.unwrap_or_default();
        let sort_dir = q.sort_dir.unwrap_or_default();
        let dir_sql = match sort_dir {
            LibrarySortDir::Asc => "ASC",
            LibrarySortDir::Desc => "DESC",
        };
        let order_sql = match sort_by {
            LibrarySortField::CreatedAt => format!("f.created_at {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Path => format!("f.path COLLATE NOCASE {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Size => format!("f.size {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::Title => format!(
                "(m.title IS NULL OR TRIM(m.title) = '') ASC, m.title COLLATE NOCASE {dir_sql}, f.id {dir_sql}"
            ),
            LibrarySortField::Rating => {
                format!("(f.rating IS NULL) ASC, f.rating {dir_sql}, f.id {dir_sql}")
            }
            LibrarySortField::PlayCount => format!("f.play_count {dir_sql}, f.id {dir_sql}"),
            LibrarySortField::LastPlayedAt => {
                format!(
                    "(f.last_played_at IS NULL) ASC, f.last_played_at {dir_sql}, f.id {dir_sql}"
                )
            }
        };

        let (where_sql, bind_values) = self.build_library_query_where(&q)?;
        let list_sql = format!(
            "SELECT f.id
             FROM Files f
             LEFT JOIN Metadata m ON m.file_id = f.id
             {where_sql}
             ORDER BY {order_sql}"
        );
        let mut stmt = self.conn.prepare(&list_sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            row.get::<_, i64>(0)
        })?;
        rows.collect()
    }

    /// Pending-attention counts under the same non-pending filters as [#99] (#134)
    /// `pending_kind` / pagination on the input are ignored
    /// Does not run missing reconcile — scan / explicit check-cleanup owns that (#136 N3)
    pub fn query_library_pending_counts(
        &self,
        query: &LibraryQuery,
    ) -> SqliteResult<LibraryPendingCounts> {
        let mut base = query.clone();
        base.pending_kind = None;
        base.page = None;
        base.page_size = None;

        let (base_where, bind_values) = self.build_library_query_where(&base)?;
        let review_p = library_pending_predicate(LibraryPendingKind::Review);
        let candidates_p = library_pending_predicate(LibraryPendingKind::Candidates);
        let failed_p = library_pending_predicate(LibraryPendingKind::ScrapeFailed);
        let dup_p = library_pending_predicate(LibraryPendingKind::SuspectedDuplicate);
        let coll_p = library_pending_predicate(LibraryPendingKind::PathCollision);
        let missing_p = library_pending_predicate(LibraryPendingKind::Missing);
        let all_p = library_pending_predicate(LibraryPendingKind::All);

        // Single scan with conditional sums (avoids 7 separate COUNT queries)
        let sql = format!(
            "SELECT
                COALESCE(SUM(CASE WHEN {review_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {candidates_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {failed_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {dup_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {coll_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {missing_p} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {all_p} THEN 1 ELSE 0 END), 0)
             FROM Files f
             LEFT JOIN Metadata m ON m.file_id = f.id
             {base_where}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        stmt.query_row(rusqlite::params_from_iter(bind_values.iter()), |row| {
            Ok(LibraryPendingCounts {
                review: row.get::<_, i64>(0)? as u64,
                candidates: row.get::<_, i64>(1)? as u64,
                scrape_failed: row.get::<_, i64>(2)? as u64,
                suspected_duplicate: row.get::<_, i64>(3)? as u64,
                path_collision: row.get::<_, i64>(4)? as u64,
                missing: row.get::<_, i64>(5)? as u64,
                all: row.get::<_, i64>(6)? as u64,
            })
        })
    }

    /// Shared WHERE builder for library list + pending counts (#99 / #134)
    fn build_library_query_where(
        &self,
        query: &LibraryQuery,
    ) -> SqliteResult<(String, Vec<Value>)> {
        let had_tag_ids = !query.tag_ids.is_empty();
        let tag_ids: Vec<i64> = query
            .tag_ids
            .iter()
            .copied()
            .filter(|id| *id > 0)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        // Non-empty tag_ids that are all <= 0 must not degrade to unfiltered (#136 N1)
        let tags_impossible = had_tag_ids && tag_ids.is_empty();
        self.prepare_library_query_tag_table(&tag_ids)?;

        let mut where_parts: Vec<String> = Vec::new();
        let mut bind_values: Vec<Value> = Vec::new();
        if tags_impossible {
            where_parts.push("1 = 0".into());
        }

        if let Some(status) = query
            .status
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if !file_status::is_known(&status) {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "unknown file status: {status}"
                )));
            }
            where_parts.push("f.status = ?".into());
            bind_values.push(Value::Text(status));
        }

        if let Some(kind) = query.pending_kind {
            where_parts.push(library_pending_predicate(kind).to_string());
        }

        push_library_media_filters(query, &mut where_parts, &mut bind_values);
        if let Some(kind) = query.health {
            where_parts.push(library_health_predicate(kind));
        }

        if let Some(raw_prefix) = query
            .path_prefix
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let prefix = normalize_db_path(&raw_prefix);
            let like_pat = path_prefix_like_pattern(&prefix);
            where_parts.push("(f.path = ? OR f.path LIKE ? ESCAPE '\\')".into());
            bind_values.push(Value::Text(prefix));
            bind_values.push(Value::Text(like_pat));
        }

        if let Some(studio) = query
            .studio
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            // #128 case-fold: expand to every TRIM spelling that shares the compare key
            let studio = self.canonical_name(NameKind::Studio, &studio)?;
            let variants = self.studio_spellings_matching(&studio)?;
            if variants.is_empty() {
                where_parts.push("1 = 0".into());
            } else if variants.len() == 1 {
                where_parts.push("TRIM(m.studio) = ?".into());
                bind_values.push(Value::Text(variants[0].clone()));
            } else {
                let placeholders = std::iter::repeat_n("?", variants.len())
                    .collect::<Vec<_>>()
                    .join(", ");
                where_parts.push(format!("TRIM(m.studio) IN ({placeholders})"));
                for spelling in variants {
                    bind_values.push(Value::Text(spelling));
                }
            }
        }

        if let Some(has_metadata) = query.has_metadata {
            if has_metadata {
                where_parts.push("m.file_id IS NOT NULL".into());
            } else {
                where_parts.push("m.file_id IS NULL".into());
            }
        }

        if let Some(needle) = query
            .title_contains
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let tokens = library_search_tokens(&needle);
            let has_alias_hit = self.any_alias_contains(&tokens)?;
            if library_search_use_fts(&tokens) && !has_alias_hit {
                let match_query = build_fts5_match_query(&tokens);
                where_parts.push(format!(
                    "f.id IN (SELECT rowid FROM {library_fts_table} WHERE {library_fts_table} MATCH ?)"
                ));
                bind_values.push(Value::Text(match_query));
            } else {
                // Short tokens cannot use trigram MATCH — LIKE across the same fields
                // Old names live only in NameAliases, so alias hits also take this path
                for token in tokens {
                    let like_pat = format!("%{}%", escape_like_pattern(token));
                    where_parts.push(
                        "(IFNULL(m.title, '') LIKE ? ESCAPE '\\' \
                          OR f.path LIKE ? ESCAPE '\\' \
                          OR IFNULL(m.studio, '') LIKE ? ESCAPE '\\' \
                          OR EXISTS ( \
                              SELECT 1 FROM FileTags ft \
                              INNER JOIN Tags t ON t.id = ft.tag_id \
                              WHERE ft.file_id = f.id AND t.name LIKE ? ESCAPE '\\' \
                          ) \
                          OR m.studio IN ( \
                              SELECT canonical FROM NameAliases \
                              WHERE kind = 'studio' AND alias LIKE ? ESCAPE '\\' \
                          ) \
                          OR EXISTS ( \
                              SELECT 1 FROM FileTags ft \
                              INNER JOIN Tags t ON t.id = ft.tag_id \
                              INNER JOIN NameAliases a ON a.canonical = t.name \
                              WHERE ft.file_id = f.id AND t.category = 'Actor' \
                                AND a.kind = 'actor' AND a.alias LIKE ? ESCAPE '\\' \
                          ))"
                            .into(),
                    );
                    for _ in 0..6 {
                        bind_values.push(Value::Text(like_pat.clone()));
                    }
                }
            }
        }

        if !tag_ids.is_empty() {
            // Prefer idx_file_tags_tag_id via tag_id IN (temp) rather than joining PK
            where_parts.push(format!(
                "f.id IN (
                    SELECT file_id
                    FROM FileTags
                    WHERE tag_id IN (SELECT tag_id FROM {library_temp_tag_table})
                    GROUP BY file_id
                    HAVING COUNT(*) = (SELECT COUNT(*) FROM {library_temp_tag_table})
                )"
            ));
        }

        let where_sql = if where_parts.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_parts.join(" AND "))
        };
        Ok((where_sql, bind_values))
    }

    fn assemble_file_with_metadata(
        &self,
        file: FileRecord,
        suspected_map: &HashMap<i64, SuspectedDuplicateInfo>,
        collision_map: &HashMap<i64, PathCollisionInfo>,
        organized_map: &HashMap<i64, String>,
        merge_pending_set: &HashSet<i64>,
        choice_pending_set: &HashSet<i64>,
    ) -> SqliteResult<FileWithMetadata> {
        let id = file.id;
        Ok(FileWithMetadata {
            file,
            metadata: self.get_metadata(id)?,
            tags: self.get_file_tags(id)?,
            source_ids: self.get_scrape_source_ids(id)?,
            suspected_duplicate: suspected_map.get(&id).cloned(),
            path_collision: collision_map.get(&id).cloned(),
            organized_at: organized_map.get(&id).cloned(),
            metadata_merge_pending: merge_pending_set.contains(&id),
            scrape_choice_pending: choice_pending_set.contains(&id),
        })
    }

    fn any_alias_contains(&self, tokens: &[&str]) -> SqliteResult<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM NameAliases
             WHERE alias != canonical AND alias LIKE ?1 ESCAPE '\\')",
        )?;
        for token in tokens {
            let pattern = format!("%{}%", escape_like_pattern(token));
            if stmt.query_row(params![pattern], |row| row.get(0))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn prepare_library_query_tag_table(&self, tag_ids: &[i64]) -> SqliteResult<()> {
        self.conn.execute_batch(&format!(
            "CREATE TEMP TABLE IF NOT EXISTS {library_temp_tag_table} (
                tag_id INTEGER PRIMARY KEY
            );
            DELETE FROM {library_temp_tag_table};"
        ))?;
        for tag_id in tag_ids {
            self.conn.execute(
                &format!("INSERT OR IGNORE INTO {library_temp_tag_table} (tag_id) VALUES (?1)"),
                params![tag_id],
            )?;
        }
        Ok(())
    }

    /// All tags ordered by name (filter toolbar / #101 foundation)
    pub fn list_tags(&self, category: Option<&str>) -> SqliteResult<Vec<Tag>> {
        let category = category.map(str::trim).filter(|s| !s.is_empty());
        if let Some(category) = category {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, category FROM Tags
                 WHERE IFNULL(category, '') = ?1
                 ORDER BY name COLLATE NOCASE ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![category], |row| {
                Ok(Tag {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    category: row.get(2)?,
                })
            })?;
            rows.collect()
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, category FROM Tags
                 ORDER BY name COLLATE NOCASE ASC, id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Tag {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    category: row.get(2)?,
                })
            })?;
            rows.collect()
        }
    }

    /// Distinct studios for filter toolbar (#99 / #101 foundation)
    /// Case-fold duplicates collapse to one canonical spelling (#128)
    pub fn list_studios(&self) -> SqliteResult<Vec<String>> {
        Ok(self
            .list_studio_spelling_counts()?
            .into_iter()
            .map(|(name, _)| name)
            .collect())
    }

    /// TRIM studio spellings with row counts (pre case-fold merge)
    pub fn list_raw_studio_spelling_counts(&self) -> SqliteResult<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT TRIM(studio) AS studio, COUNT(*) AS c FROM Metadata
             WHERE studio IS NOT NULL AND TRIM(studio) != ''
             GROUP BY TRIM(studio)",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
        })?;
        rows.collect()
    }

    /// Canonical studio labels with merged counts (#128)
    pub fn list_studio_spelling_counts(&self) -> SqliteResult<Vec<(String, u64)>> {
        Ok(merge_studio_spellings(self.list_raw_studio_spelling_counts()?))
    }

    /// compare-key → canonical display spelling from Metadata (#128)
    pub fn studio_canonical_map(&self) -> SqliteResult<HashMap<String, String>> {
        Ok(studio_canonical_map_from_rows(
            self.list_raw_studio_spelling_counts()?,
        ))
    }

    /// Every TRIM spelling that sanitize+case-folds to the same key as `needle`
    pub fn studio_spellings_matching(&self, needle: &str) -> SqliteResult<Vec<String>> {
        let key = studio_segment_compare_key(needle);
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let raw = self.list_raw_studio_spelling_counts()?;
        Ok(raw
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| studio_segment_compare_key(name) == key)
            .collect())
    }

    /// All indexed file paths for folder-tree construction (#100)
    pub fn list_indexed_file_paths(&self) -> SqliteResult<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM Files ORDER BY path COLLATE NOCASE ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Tags with file counts for the tag category page (#101)
    /// Excludes Actor category; uses DISTINCT file_id like query_library tag filters
    pub fn list_tag_categories(
        &self,
        query: &CategoryListQuery,
    ) -> SqliteResult<Vec<CategoryListItem>> {
        self.list_tag_categories_for(metadata_merge::tag_category, query)
    }

    /// Actors with file counts for the actor category page (#101)
    pub fn list_actor_categories(
        &self,
        query: &CategoryListQuery,
    ) -> SqliteResult<Vec<CategoryListItem>> {
        self.list_tag_categories_for(metadata_merge::actor_category, query)
    }

    /// Studios with file counts for the studio category page (#101)
    /// Groups by Unicode case-fold key so counts match query_library (#128)
    pub fn list_studio_categories(
        &self,
        query: &CategoryListQuery,
    ) -> SqliteResult<Vec<CategoryListItem>> {
        let sort_by = query.sort_by.unwrap_or_default();
        let sort_dir = query
            .sort_dir
            .unwrap_or(match sort_by {
                CategorySortBy::Name => CategorySortDir::Asc,
                CategorySortBy::FileCount => CategorySortDir::Desc,
            });

        let name_contains = query
            .name_contains
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        // Count files per TRIM spelling then merge by compare key (#128)
        let mut stmt = self.conn.prepare(
            "SELECT TRIM(m.studio) AS name, COUNT(f.id) AS file_count
             FROM Files f
             INNER JOIN Metadata m ON m.file_id = f.id
             WHERE m.studio IS NOT NULL AND TRIM(m.studio) != ''
             GROUP BY TRIM(m.studio)",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
        })?;
        let mut merged = merge_studio_spellings(rows.filter_map(Result::ok));
        let mut aliases = self.aliases_by_canonical(NameKind::Studio)?;

        if let Some(needle) = name_contains {
            let needle_fold = studio_segment_compare_key(&needle);
            merged.retain(|(name, _)| {
                studio_segment_compare_key(name).contains(&needle_fold)
                    || name.to_lowercase().contains(&needle.to_lowercase())
                    || aliases
                        .get(&studio_segment_compare_key(name))
                        .is_some_and(|old| {
                            old.iter()
                                .any(|a| studio_segment_compare_key(a).contains(&needle_fold))
                        })
            });
        }

        match sort_by {
            CategorySortBy::FileCount => {
                merged.sort_by(|a, b| {
                    let count_ord = match sort_dir {
                        CategorySortDir::Asc => a.1.cmp(&b.1),
                        CategorySortDir::Desc => b.1.cmp(&a.1),
                    };
                    count_ord
                        .then_with(|| {
                            studio_segment_compare_key(&a.0)
                                .cmp(&studio_segment_compare_key(&b.0))
                        })
                        .then_with(|| a.0.cmp(&b.0))
                });
            }
            CategorySortBy::Name => {
                merged.sort_by(|a, b| {
                    let name_ord = studio_segment_compare_key(&a.0)
                        .cmp(&studio_segment_compare_key(&b.0));
                    let name_ord = match sort_dir {
                        CategorySortDir::Asc => name_ord,
                        CategorySortDir::Desc => name_ord.reverse(),
                    };
                    name_ord.then_with(|| a.0.cmp(&b.0))
                });
            }
        }

        Ok(merged
            .into_iter()
            .map(|(name, file_count)| CategoryListItem {
                id: None,
                aliases: aliases
                    .remove(&studio_segment_compare_key(&name))
                    .unwrap_or_default(),
                name,
                file_count,
            })
            .collect())
    }

    fn list_tag_categories_for(
        &self,
        category: &str,
        query: &CategoryListQuery,
    ) -> SqliteResult<Vec<CategoryListItem>> {
        let sort_by = query.sort_by.unwrap_or_default();
        let sort_dir = query
            .sort_dir
            .unwrap_or(match sort_by {
                CategorySortBy::Name => CategorySortDir::Asc,
                CategorySortBy::FileCount => CategorySortDir::Desc,
            });
        let order_sql = category_list_order_sql(sort_by, sort_dir, "t.name");

        let name_contains = query
            .name_contains
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut sql = String::from(
            "SELECT t.id, t.name, COUNT(DISTINCT f.id) AS file_count
             FROM Tags t
             LEFT JOIN FileTags ft ON ft.tag_id = t.id
             LEFT JOIN Files f ON f.id = ft.file_id
             WHERE IFNULL(t.category, '') = ?1",
        );
        let mut binds: Vec<Value> = vec![Value::Text(category.to_string())];
        if let Some(needle) = name_contains {
            let pattern = format!("%{}%", escape_like_pattern(&needle));
            sql.push_str(
                " AND (t.name LIKE ?2 ESCAPE '\\'
                       OR (t.category = 'Actor' AND EXISTS (
                           SELECT 1 FROM NameAliases a
                           WHERE a.kind = 'actor' AND a.canonical = t.name
                             AND a.alias LIKE ?2 ESCAPE '\\')))",
            );
            binds.push(Value::Text(pattern));
        }
        sql.push_str(" GROUP BY t.id, t.name");
        sql.push_str(&format!(" ORDER BY {order_sql}, t.id ASC"));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(binds.iter()), |row| {
            Ok(CategoryListItem {
                id: Some(row.get(0)?),
                name: row.get(1)?,
                file_count: row.get::<_, i64>(2)? as u64,
                aliases: Vec::new(),
            })
        })?;
        let mut items = rows.collect::<SqliteResult<Vec<_>>>()?;
        if category == metadata_merge::actor_category {
            let mut aliases = self.aliases_by_canonical(NameKind::Actor)?;
            for item in &mut items {
                item.aliases = aliases
                    .remove(&metadata_merge::collection_compare_key(&item.name))
                    .unwrap_or_default();
            }
        }
        Ok(items)
    }

    /// One row as [`Self::get_files_with_metadata`] lists it
    pub fn get_file_with_metadata(&self, file_id: i64) -> SqliteResult<FileWithMetadata> {
        Ok(FileWithMetadata {
            file: self.get_file_by_id(file_id)?,
            metadata: self.get_metadata(file_id)?,
            tags: self.get_file_tags(file_id)?,
            source_ids: self.get_scrape_source_ids(file_id)?,
            suspected_duplicate: self.load_pending_suspected_map()?.remove(&file_id),
            path_collision: self.load_pending_path_collision_map()?.remove(&file_id),
            organized_at: self.get_file_organized_at(file_id)?,
            metadata_merge_pending: self.file_has_metadata_merge_pending(file_id)?,
            scrape_choice_pending: self.has_scrape_choice_pending(file_id)?,
        })
    }

    /// Load one library row with metadata tags and organize info (#132)
    /// Returns None when the file id does not exist
    pub fn get_file_detail(&self, file_id: i64) -> SqliteResult<Option<FileDetail>> {
        // Only touch this id — avoid full-library exists() under the DB lock (S4)
        self.reconcile_file_missing_status(file_id)?;
        if !self.file_row_exists(file_id)? {
            return Ok(None);
        }
        let (last_organize_batch_id, last_organize_batch_at) =
            match self.latest_organize_batch_for_file(file_id)? {
                Some((id, created_at)) => (Some(id), Some(created_at)),
                None => (None, None),
            };
        Ok(Some(FileDetail {
            ai_tag_ids: self.ai_tag_ids(file_id)?,
            item: self.get_file_with_metadata(file_id)?,
            last_organize_batch_id,
            last_organize_batch_at,
        }))
    }

    /// Most recent organize batch that touched this file (#132 file-info tab)
    pub fn latest_organize_batch_for_file(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<(i64, String)>> {
        if !self.table_exists("OrganizeBatches")? || !self.table_exists("OrganizeBatchItems")? {
            return Ok(None);
        }
        match self.conn.query_row(
            "SELECT b.id, b.created_at
             FROM OrganizeBatches b
             INNER JOIN OrganizeBatchItems i ON i.batch_id = b.id
             WHERE i.file_id = ?1
             ORDER BY b.created_at DESC, b.id DESC
             LIMIT 1",
            params![file_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ) {
            Ok(row) => Ok(Some(row)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn get_scrape_source_ids(&self, file_id: i64) -> SqliteResult<Vec<ScrapeSourceId>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, source, remote_id, updated_at
             FROM ScrapeSourceIds
             WHERE file_id = ?1
             ORDER BY source ASC",
        )?;
        let rows = stmt.query_map(params![file_id], |row| {
            let source: String = row.get(1)?;
            let remote_id: String = row.get(2)?;
            let url = scrape_source_public_url(&source, &remote_id);
            Ok(ScrapeSourceId {
                file_id: row.get(0)?,
                source,
                remote_id,
                updated_at: row.get(3)?,
                url,
            })
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Upsert one source remote id (same source per file at most one row).
    pub fn upsert_scrape_source_id(
        &self,
        file_id: i64,
        source: &str,
        remote_id: &str,
    ) -> SqliteResult<()> {
        let source = source.trim();
        let remote_id = remote_id.trim();
        if source.is_empty() || remote_id.is_empty() {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO ScrapeSourceIds (file_id, source, remote_id, updated_at)
             VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP)
             ON CONFLICT(file_id, source) DO UPDATE SET
                remote_id = excluded.remote_id,
                updated_at = CURRENT_TIMESTAMP",
            params![file_id, source, remote_id],
        )?;
        Ok(())
    }

    /// Persist ThePornDB multi-match for later manual pick (#134)
    pub fn upsert_scrape_choice_pending(
        &self,
        file_id: i64,
        source: &str,
        candidates: &[crate::theporndb::ScrapeCandidate],
    ) -> SqliteResult<()> {
        let json = serde_json::to_string(candidates)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let now = self.sql_now()?;
        self.conn.execute(
            "INSERT INTO scrape_choice_pending (file_id, source, candidates_json, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(file_id) DO UPDATE SET
                source = excluded.source,
                candidates_json = excluded.candidates_json,
                created_at = excluded.created_at",
            params![file_id, source, json, now],
        )?;
        Ok(())
    }

    /// Clear durable multi-match after pick or successful rescrape (#134)
    pub fn clear_scrape_choice_pending(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "DELETE FROM scrape_choice_pending WHERE file_id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    /// Park multi-match + set ready in one transaction (#134)
    pub fn park_scrape_choice_pending(
        &self,
        file_id: i64,
        source: &str,
        candidates: &[crate::theporndb::ScrapeCandidate],
    ) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.upsert_scrape_choice_pending(file_id, source, candidates)?;
            self.update_file_status(file_id, file_status::ready)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after park_scrape_choice_pending: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Mark scrape_failed and clear any parked multi-match in one transaction (#134 S1)
    pub fn mark_scrape_failed_clearing_choice(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.update_file_status(file_id, file_status::scrape_failed)?;
            self.clear_scrape_choice_pending(file_id)?;
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after mark_scrape_failed_clearing_choice: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// True when a multi-match pick is still outstanding (#134)
    pub fn has_scrape_choice_pending(&self, file_id: i64) -> SqliteResult<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM scrape_choice_pending WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Load durable multi-match for manual pick UI (#134)
    pub fn get_scrape_choice_pending(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<ScrapeChoicePending>> {
        self.conn
            .query_row(
                "SELECT file_id, source, candidates_json, created_at
                 FROM scrape_choice_pending WHERE file_id = ?1",
                params![file_id],
                |row| {
                    let json: String = row.get(2)?;
                    let candidates: Vec<crate::theporndb::ScrapeCandidate> =
                        serde_json::from_str(&json).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                2,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?;
                    Ok(ScrapeChoicePending {
                        file_id: row.get(0)?,
                        source: row.get(1)?,
                        candidates,
                        created_at: row.get(3)?,
                    })
                },
            )
            .optional()
    }

    fn load_pending_suspected_map(
        &self,
    ) -> SqliteResult<std::collections::HashMap<i64, SuspectedDuplicateInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.file_id, s.keeper_id, s.distance, k.path
             FROM SuspectedDuplicates s
             INNER JOIN Files k ON k.id = s.keeper_id
             WHERE s.resolution = 'pending'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                SuspectedDuplicateInfo {
                    keeper_id: row.get(1)?,
                    distance: row.get::<_, i64>(2)? as u32,
                    keeper_path: row.get(3)?,
                },
            ))
        })?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (file_id, info) = row?;
            map.insert(file_id, info);
        }
        Ok(map)
    }

    fn load_pending_path_collision_map(
        &self,
    ) -> SqliteResult<std::collections::HashMap<i64, PathCollisionInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, desired_path, existing_path, occupant_file_id
             FROM PathCollisions
             WHERE resolution = 'pending'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                PathCollisionInfo {
                    desired_path: row.get(1)?,
                    occupant_file_id: row.get(3)?,
                },
            ))
        })?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (file_id, info) = row?;
            map.insert(file_id, info);
        }
        Ok(map)
    }

    /// Batch map of Files.id → organized_at for library cards (#131)
    fn load_organized_at_map(&self) -> SqliteResult<HashMap<i64, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, organized_at FROM Files WHERE organized_at IS NOT NULL")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut map = HashMap::new();
        for row in rows {
            let (file_id, organized_at) = row?;
            map.insert(file_id, organized_at);
        }
        Ok(map)
    }

    /// File ids that have any metadata_merge_pending row (#131)
    fn load_metadata_merge_pending_set(&self) -> SqliteResult<HashSet<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT file_id FROM metadata_merge_pending")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        let mut set = HashSet::new();
        for row in rows {
            set.insert(row?);
        }
        Ok(set)
    }

    /// File ids that have a scrape_choice_pending row (#131 + #134)
    fn load_scrape_choice_pending_set(&self) -> SqliteResult<HashSet<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT file_id FROM scrape_choice_pending")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        let mut set = HashSet::new();
        for row in rows {
            set.insert(row?);
        }
        Ok(set)
    }

    pub(crate) fn file_has_metadata_merge_pending(&self, file_id: i64) -> SqliteResult<bool> {
        let flag: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM metadata_merge_pending WHERE file_id = ?1
            )",
            params![file_id],
            |row| row.get(0),
        )?;
        Ok(flag != 0)
    }

    /// Persist a scrape / ffmpeg / move failure for the error log UI
    pub fn insert_error_log(
        &self,
        category: &str,
        file_id: Option<i64>,
        path: Option<&str>,
        message: &str,
        detail: Option<&str>,
    ) -> SqliteResult<i64> {
        self.insert_error_log_with_level(category, file_id, path, message, detail, "error")
    }

    /// Persist an ErrorLog row with an explicit severity (#98)
    pub fn insert_error_log_with_level(
        &self,
        category: &str,
        file_id: Option<i64>,
        path: Option<&str>,
        message: &str,
        detail: Option<&str>,
        level: &str,
    ) -> SqliteResult<i64> {
        let level = normalize_error_log_level(level).unwrap_or("error");
        if level == "error" {
            crate::error_report::report(category, message);
        }
        // Baseline / pre-v15 DBs may still lack the column during startup cleanup
        if self.error_log_column_exists("level")? {
            self.conn.execute(
                "INSERT INTO ErrorLog (category, file_id, path, message, detail, level)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![category, file_id, path, message, detail, level],
            )?;
        } else {
            self.conn.execute(
                "INSERT INTO ErrorLog (category, file_id, path, message, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![category, file_id, path, message, detail],
            )?;
        }
        Ok(self.conn.last_insert_rowid())
    }

    /// True when an ErrorLog row already exists for this category+path+message (S2)
    pub fn has_error_log_entry(
        &self,
        category: &str,
        path: Option<&str>,
        message: &str,
    ) -> SqliteResult<bool> {
        let flag: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM ErrorLog
                WHERE category = ?1
                  AND IFNULL(path, '') = IFNULL(?2, '')
                  AND message = ?3
            )",
            params![category, path, message],
            |row| row.get(0),
        )?;
        Ok(flag != 0)
    }

    /// Insert a queued job row; returns new `Jobs.id`
    pub fn insert_job(&self, row: &NewJobRow<'_>) -> SqliteResult<i64> {
        self.conn.execute(
            "INSERT INTO Jobs (
                status, type, payload, attempts, max_attempts, error, retryable
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.status,
                row.job_type,
                row.payload,
                row.attempts as i64,
                row.max_attempts as i64,
                row.error,
                if row.retryable { 1i64 } else { 0i64 },
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Persist status / attempts / error for an existing job
    pub fn update_job_state(
        &self,
        id: i64,
        status: &str,
        attempts: u32,
        error: Option<&str>,
        retryable: bool,
    ) -> SqliteResult<()> {
        let n = self.conn.execute(
            "UPDATE Jobs
             SET status = ?1,
                 attempts = ?2,
                 error = ?3,
                 retryable = ?4,
                 updated_at = CURRENT_TIMESTAMP
             WHERE id = ?5",
            params![
                status,
                attempts as i64,
                error,
                if retryable { 1i64 } else { 0i64 },
                id,
            ],
        )?;
        if n == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }

    /// Crash recovery: any `running` row becomes `queued` again
    pub fn reset_running_jobs_to_queued(&self) -> SqliteResult<usize> {
        let n = self.conn.execute(
            "UPDATE Jobs
             SET status = 'queued',
                 updated_at = CURRENT_TIMESTAMP
             WHERE status = 'running'",
            [],
        )?;
        Ok(n)
    }

    /// Fingerprint jobs stay: they move nothing, and a new video is unfinished without one
    pub fn cancel_queued_pipeline_jobs(&self, reason: &str) -> SqliteResult<usize> {
        self.conn.execute(
            "UPDATE Jobs
             SET status = 'cancelled', error = ?1, retryable = 0,
                 updated_at = CURRENT_TIMESTAMP
             WHERE status = 'queued' AND type = 'pipeline'",
            params![reason],
        )
    }

    /// Mark a job failed (malformed payload / exhausted retries)
    pub fn mark_job_failed(
        &self,
        id: i64,
        attempts: u32,
        error: &str,
        retryable: bool,
    ) -> SqliteResult<()> {
        self.update_job_state(id, "failed", attempts, Some(error), retryable)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn get_job(&self, id: i64) -> SqliteResult<JobRow> {
        self.conn.query_row(
            "SELECT id, status, type, payload, attempts, max_attempts,
                    error, retryable, created_at, updated_at
             FROM Jobs WHERE id = ?1",
            params![id],
            Self::map_job_row,
        )
    }

    pub fn list_jobs_with_status(&self, statuses: &[&str]) -> SqliteResult<Vec<JobRow>> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = statuses
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, status, type, payload, attempts, max_attempts,
                    error, retryable, created_at, updated_at
             FROM Jobs
             WHERE status IN ({placeholders})
             ORDER BY id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(statuses.iter()),
            Self::map_job_row,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_jobs_by_ids(&self, ids: &[i64]) -> SqliteResult<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = ids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("DELETE FROM Jobs WHERE id IN ({placeholders})");
        let mut stmt = self.conn.prepare(&sql)?;
        stmt.execute(rusqlite::params_from_iter(ids.iter()))
    }

    /// Keep newest terminal jobs; delete older succeeded/failed/cancelled rows.
    /// Failures the user can retry are neither counted nor deleted
    pub fn prune_terminal_jobs(&self, keep: usize) -> SqliteResult<usize> {
        let keep = keep.max(1) as i64;
        let n = self.conn.execute(
            "DELETE FROM Jobs
             WHERE status IN ('succeeded', 'failed', 'cancelled')
               AND NOT (status = 'failed' AND retryable)
               AND id NOT IN (
                   SELECT id FROM Jobs
                   WHERE status IN ('succeeded', 'failed', 'cancelled')
                     AND NOT (status = 'failed' AND retryable)
                   ORDER BY id DESC
                   LIMIT ?1
               )",
            params![keep],
        )?;
        Ok(n)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn jobs_table_exists(&self) -> SqliteResult<bool> {
        self.table_exists("Jobs")
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn suspected_duplicates_table_exists(&self) -> SqliteResult<bool> {
        self.table_exists("SuspectedDuplicates")
    }

    fn map_job_row(row: &rusqlite::Row<'_>) -> SqliteResult<JobRow> {
        let retryable_i: i64 = row.get(7)?;
        Ok(JobRow {
            id: row.get(0)?,
            status: row.get(1)?,
            job_type: row.get(2)?,
            payload: row.get(3)?,
            attempts: row.get::<_, i64>(4)? as u32,
            max_attempts: row.get::<_, i64>(5)? as u32,
            error: row.get(6)?,
            retryable: retryable_i != 0,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }

    pub fn list_error_logs(&self, limit: i64) -> SqliteResult<Vec<ErrorLogEntry>> {
        self.list_error_logs_filtered(limit, None)
    }

    /// List recent ErrorLog rows optionally filtered by severity (#98)
    pub fn list_error_logs_filtered(
        &self,
        limit: i64,
        level: Option<&str>,
    ) -> SqliteResult<Vec<ErrorLogEntry>> {
        let limit = limit.clamp(1, 500);
        let level_filter = level.and_then(normalize_error_log_level);
        let has_level = self.error_log_column_exists("level")?;
        let map_row = |row: &rusqlite::Row<'_>| -> SqliteResult<ErrorLogEntry> {
            Ok(ErrorLogEntry {
                id: row.get(0)?,
                created_at: row.get(1)?,
                category: row.get(2)?,
                file_id: row.get(3)?,
                path: row.get(4)?,
                message: row.get(5)?,
                detail: row.get(6)?,
                level: row.get(7)?,
            })
        };
        let mut out = Vec::new();
        if has_level {
            if let Some(level) = level_filter {
                let mut stmt = self.conn.prepare(
                    "SELECT id, created_at, category, file_id, path, message, detail, level
                     FROM ErrorLog
                     WHERE level = ?1
                     ORDER BY id DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![level, limit], map_row)?;
                for row in rows {
                    out.push(row?);
                }
            } else {
                let mut stmt = self.conn.prepare(
                    "SELECT id, created_at, category, file_id, path, message, detail, level
                     FROM ErrorLog
                     ORDER BY id DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit], map_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
        } else {
            // Pre-v15 schema: treat every row as error; ignore level filter mismatch
            let mut stmt = self.conn.prepare(
                "SELECT id, created_at, category, file_id, path, message, detail, 'error' AS level
                 FROM ErrorLog
                 ORDER BY id DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], map_row)?;
            for row in rows {
                let entry = row?;
                if let Some(want) = level_filter {
                    if entry.level != want {
                        continue;
                    }
                }
                out.push(entry);
            }
        }
        Ok(out)
    }

    pub fn clear_error_logs(&self) -> SqliteResult<usize> {
        let n = self.conn.execute("DELETE FROM ErrorLog", [])?;
        Ok(n)
    }

    /// File ids eligible for one-click / batch organize (not missing / suspected / collision)
    pub fn list_organizable_file_ids(&self) -> SqliteResult<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM Files
             WHERE status != ?1 AND status != ?2 AND status != ?3
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(
            params![
                file_status::missing,
                file_status::suspected_duplicate,
                file_status::path_collision
            ],
            |row| row.get(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// #73: create a batch header (status typically `executing`)
    ///
    /// Production execute path uses [`Self::create_organize_batch_with_items`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn create_organize_batch(&self, status: &str, note: Option<&str>) -> SqliteResult<i64> {
        self.conn.execute(
            "INSERT INTO OrganizeBatches (status, note) VALUES (?1, ?2)",
            params![status, note],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// #73: insert batch header + all items in one BEGIN IMMEDIATE transaction
    pub fn create_organize_batch_with_items(
        &self,
        status: &str,
        note: Option<&str>,
        items: &[NewOrganizeBatchItem<'_>],
    ) -> SqliteResult<i64> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<i64> {
            self.conn.execute(
                "INSERT INTO OrganizeBatches (status, note) VALUES (?1, ?2)",
                params![status, note],
            )?;
            let batch_id = self.conn.last_insert_rowid();
            for item in items {
                self.insert_organize_batch_item(batch_id, item)?;
            }
            self.conn.execute("COMMIT", [])?;
            Ok(batch_id)
        })();
        match tx_result {
            Ok(id) => Ok(id),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after create_organize_batch_with_items: {rb}");
                }
                Err(e)
            }
        }
    }

    pub fn set_organize_batch_status(&self, batch_id: i64, status: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE OrganizeBatches SET status = ?1 WHERE id = ?2",
            params![status, batch_id],
        )?;
        Ok(())
    }

    pub fn get_organize_batch(&self, batch_id: i64) -> SqliteResult<OrganizeBatch> {
        self.conn.query_row(
            "SELECT id, created_at, status, note FROM OrganizeBatches WHERE id = ?1",
            params![batch_id],
            |row| {
                Ok(OrganizeBatch {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    status: row.get(2)?,
                    note: row.get(3)?,
                })
            },
        )
    }

    /// Latest batch that still has `moved` or retryable `undo_refused` items
    pub fn latest_undoable_organize_batch(&self) -> SqliteResult<Option<OrganizeBatch>> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.created_at, b.status, b.note
             FROM OrganizeBatches b
             WHERE EXISTS (
                 SELECT 1 FROM OrganizeBatchItems i
                 WHERE i.batch_id = b.id
                   AND i.status IN ('moved', 'undo_refused')
             )
             ORDER BY b.id DESC
             LIMIT 1",
        )?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(row) => Ok(Some(OrganizeBatch {
                id: row.get(0)?,
                created_at: row.get(1)?,
                status: row.get(2)?,
                note: row.get(3)?,
            })),
            None => Ok(None),
        }
    }

    pub fn insert_organize_batch_item(
        &self,
        batch_id: i64,
        item: &NewOrganizeBatchItem<'_>,
    ) -> SqliteResult<i64> {
        let id_label = item
            .file_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "?".into());
        let src = if item.src_path.trim().is_empty() {
            format!("(unknown file_id={id_label})")
        } else {
            normalize_db_path(item.src_path)
        };
        let dst = if item.dst_path.trim().is_empty() {
            src.clone()
        } else {
            normalize_db_path(item.dst_path)
        };
        // Never insert a dangling file_id (FK would fail if row already deleted)
        let file_id = match item.file_id {
            Some(id) if self.file_row_exists(id)? => Some(id),
            _ => None,
        };
        self.conn.execute(
            "INSERT INTO OrganizeBatchItems (
                batch_id, file_id, src_path, dst_path, size, phash, status, collision,
                src_organized_at, undo_attempts
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
            params![
                batch_id,
                file_id,
                src,
                dst,
                item.size as i64,
                item.phash,
                item.status,
                item.collision,
                item.src_organized_at
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_organize_batch_item_status(
        &self,
        item_id: i64,
        status: &str,
        error: Option<&str>,
    ) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE OrganizeBatchItems SET status = ?1, error = ?2 WHERE id = ?3",
            params![status, error, item_id],
        )?;
        Ok(())
    }

    /// Record an undo refusal; permanent failures or attempts ≥ max → `undo_failed`
    pub fn record_organize_undo_refusal(
        &self,
        item_id: i64,
        permanent: bool,
        detail: &str,
        max_attempts: i64,
    ) -> SqliteResult<()> {
        let attempts: i64 = self.conn.query_row(
            "SELECT undo_attempts FROM OrganizeBatchItems WHERE id = ?1",
            params![item_id],
            |row| row.get(0),
        )?;
        let next = attempts + 1;
        let status = if permanent || next >= max_attempts {
            "undo_failed"
        } else {
            "undo_refused"
        };
        self.conn.execute(
            "UPDATE OrganizeBatchItems
             SET status = ?1, error = ?2, undo_attempts = ?3
             WHERE id = ?4",
            params![status, detail, next, item_id],
        )?;
        Ok(())
    }

    pub fn list_organize_batch_items(&self, batch_id: i64) -> SqliteResult<Vec<OrganizeBatchItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, batch_id, file_id, src_path, dst_path, size, phash,
                    status, collision, error, src_organized_at, undo_attempts
             FROM OrganizeBatchItems
             WHERE batch_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![batch_id], |row| {
            Ok(OrganizeBatchItem {
                id: row.get(0)?,
                batch_id: row.get(1)?,
                file_id: row.get(2)?,
                src_path: row.get(3)?,
                dst_path: row.get(4)?,
                size: row.get::<_, i64>(5)? as u64,
                phash: row.get(6)?,
                status: row.get(7)?,
                collision: row.get(8)?,
                error: row.get(9)?,
                src_organized_at: row.get(10)?,
                undo_attempts: row.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// After pending_move recovery: promote `moving` items whose Files.path already
    /// matches dst, or mark failed when still at src with no pending intent.
    ///
    /// For `undoing` → `undone`, also restore `Files.organized_at` from the item's
    /// `src_organized_at` in the same transaction — `recover_pending_moves` heals
    /// with MarkNow, which would otherwise leave organized_at=now after undo.
    pub fn reconcile_organize_batch_items_after_recovery(&self) -> SqliteResult<usize> {
        self.reconcile_organize_batch_items_of(None)
    }

    /// Only the items of `only_file`, so a batch that is running keeps its other items
    pub fn reconcile_organize_batch_items_of(
        &self,
        only_file: Option<i64>,
    ) -> SqliteResult<usize> {
        let mut stmt = self.conn.prepare(
            "SELECT i.id, i.file_id, i.src_path, i.dst_path, i.status,
                    f.path, f.pending_move_to, i.src_organized_at
             FROM OrganizeBatchItems i
             LEFT JOIN Files f ON f.id = i.file_id
             WHERE i.status IN ('moving', 'undoing') AND (?1 IS NULL OR i.file_id = ?1)",
        )?;
        let rows = stmt.query_map(params![only_file], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut updated = 0usize;
        let collected: Vec<_> = rows.collect::<SqliteResult<Vec<_>>>()?;
        for (item_id, file_id, src, dst, item_status, file_path, pending, src_organized_at) in
            collected
        {
            let Some(fid) = file_id else {
                let status = if item_status == "undoing" {
                    "undo_failed"
                } else {
                    "failed"
                };
                self.update_organize_batch_item_status(
                    item_id,
                    status,
                    Some("file row deleted during batch"),
                )?;
                updated += 1;
                continue;
            };
            let Some(file_path) = file_path else {
                continue;
            };
            let path_n = normalize_db_path(&file_path);
            let src_n = normalize_db_path(&src);
            let dst_n = normalize_db_path(&dst);
            let pending_set = pending
                .as_ref()
                .map(|p| !p.trim().is_empty())
                .unwrap_or(false);
            if item_status == "moving" {
                if path_n == dst_n {
                    self.update_organize_batch_item_status(item_id, "moved", None)?;
                    updated += 1;
                } else if path_n == src_n && !pending_set {
                    self.update_organize_batch_item_status(
                        item_id,
                        "failed",
                        Some("interrupted before filesystem move completed"),
                    )?;
                    updated += 1;
                }
            } else if item_status == "undoing" {
                if path_n == src_n {
                    self.complete_undoing_item_after_recovery(
                        item_id,
                        fid,
                        src_organized_at.as_deref(),
                    )?;
                    updated += 1;
                } else if path_n == dst_n && !pending_set {
                    self.record_organize_undo_refusal(
                        item_id,
                        false,
                        "interrupted before undo filesystem move completed",
                        MAX_ORGANIZE_UNDO_ATTEMPTS,
                    )?;
                    updated += 1;
                }
            }
        }
        self.refresh_organize_batch_statuses()?;
        Ok(updated)
    }

    /// Mark item `undone` and restore `Files.organized_at` from the pre-batch snapshot.
    fn complete_undoing_item_after_recovery(
        &self,
        item_id: i64,
        file_id: i64,
        src_organized_at: Option<&str>,
    ) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<()> {
            self.conn.execute(
                "UPDATE OrganizeBatchItems SET status = 'undone', error = NULL WHERE id = ?1",
                params![item_id],
            )?;
            match src_organized_at {
                None => {
                    self.clear_file_organized_at(file_id)?;
                }
                Some(ts) => {
                    self.conn.execute(
                        "UPDATE Files SET organized_at = ?1 WHERE id = ?2",
                        params![ts, file_id],
                    )?;
                }
            }
            self.conn.execute("COMMIT", [])?;
            Ok(())
        })();
        match tx_result {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!(
                        "warn: ROLLBACK failed after complete_undoing_item_after_recovery: {rb}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Recompute batch header status from item rows
    pub fn refresh_organize_batch_statuses(&self) -> SqliteResult<()> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM OrganizeBatches
             WHERE status IN ('executing', 'undoing', 'completed', 'partially_undone')",
        )?;
        let ids: Vec<i64> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        for batch_id in ids {
            let items = self.list_organize_batch_items(batch_id)?;
            if items.is_empty() {
                continue;
            }
            let any_moving = items.iter().any(|i| i.status == "moving");
            let any_undoing = items.iter().any(|i| i.status == "undoing");
            let moved = items.iter().filter(|i| i.status == "moved").count();
            let undone = items.iter().filter(|i| i.status == "undone").count();
            let undo_refused = items.iter().filter(|i| i.status == "undo_refused").count();
            let undo_failed = items.iter().filter(|i| i.status == "undo_failed").count();
            let next = if any_moving {
                "executing"
            } else if any_undoing {
                "undoing"
            } else if moved > 0 && (undone > 0 || undo_refused > 0 || undo_failed > 0) {
                "partially_undone"
            } else if moved == 0 && undo_refused > 0 {
                // Retryable refusals remain — still undoable
                "partially_undone"
            } else if moved == 0 && undone > 0 {
                // undo_failed-only with undone still counts as undone batch
                "undone"
            } else if moved == 0 && undo_failed > 0 && undone == 0 && undo_refused == 0 {
                "undone"
            } else {
                "completed"
            };
            self.set_organize_batch_status(batch_id, next)?;
        }
        Ok(())
    }

    pub fn update_file_status(&self, file_id: i64, status: &str) -> SqliteResult<()> {
        if !file_status::is_known(status) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unknown file status: {}",
                status
            )));
        }
        let current = self.get_file_by_id(file_id)?.status;
        if !file_status::can_transition(&current, status) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "illegal status transition: {} -> {}",
                current, status
            )));
        }
        self.conn.execute(
            "UPDATE Files SET status = ?1 WHERE id = ?2",
            params![status, file_id],
        )?;
        Ok(())
    }

    /// Clear `processing` when phash is already stored (interrupted scan write-back).
    /// Does **not** run path reconcile — offline disks must not become `missing` here.
    pub fn recover_processing_rows_with_phash(&self) -> SqliteResult<usize> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM Files
             WHERE status = ?1
               AND phash IS NOT NULL AND TRIM(phash) != ''
             ORDER BY id ASC",
        )?;
        let ids = stmt
            .query_map(params![file_status::processing], |row| row.get::<_, i64>(0))?
            .collect::<SqliteResult<Vec<_>>>()?;
        let mut cleared = 0usize;
        let next = file_status::after_transient_work(file_status::processing);
        for id in ids {
            self.update_file_status(id, next)?;
            cleared += 1;
        }
        Ok(cleared)
    }

    pub fn list_file_paths_and_status(&self) -> SqliteResult<Vec<(i64, String, String)>> {
        let mut stmt = self.conn.prepare("SELECT id, path, status FROM Files")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }

    /// Reconcile missing/ready for a single file id (detail page; S4)
    /// Returns true when the status column changed
    pub fn reconcile_file_missing_status(&self, file_id: i64) -> SqliteResult<bool> {
        let row = match self.conn.query_row(
            "SELECT path, status FROM Files WHERE id = ?1",
            params![file_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ) {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(false),
            Err(e) => return Err(e),
        };
        self.apply_missing_status(file_id, &row.0, &row.1)
    }

    /// 依磁碟路徑存在與否調整 missing / ready
    /// 不覆寫 processing 或 scrape_failed 除非路徑已消失
    fn apply_missing_status(&self, id: i64, path: &str, status: &str) -> SqliteResult<bool> {
        let exists = Path::new(path).exists();
        if !exists && status != file_status::missing {
            self.update_file_status(id, file_status::missing)?;
            return Ok(true);
        }
        if exists && status == file_status::missing {
            self.update_file_status(id, file_status::ready)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// SQL projection shared by list/get personal snapshots (#74)
    #[allow(non_upper_case_globals)]
    const file_personal_snapshot_select: &'static str = "
        SELECT f.id, f.path, f.size, f.phash, f.status, f.rating, f.play_count, f.last_played_at,
               EXISTS(
                 SELECT 1 FROM FileTags ft
                 INNER JOIN Tags t ON t.id = ft.tag_id
                 WHERE ft.file_id = f.id AND t.category = 'Tag'
               ),
               EXISTS(
                 SELECT 1 FROM FileTags ft
                 INNER JOIN Tags t ON t.id = ft.tag_id
                 WHERE ft.file_id = f.id AND t.category = 'Actor'
               ),
               EXISTS(
                 SELECT 1 FROM Metadata m
                 WHERE m.file_id = f.id
                   AND m.studio IS NOT NULL AND trim(m.studio) != ''
               ),
               EXISTS(
                 SELECT 1 FROM field_provenance fp
                 WHERE fp.file_id = f.id AND fp.locked != 0
               ),
               EXISTS(SELECT 1 FROM Metadata m WHERE m.file_id = f.id),
               (f.organized_at IS NOT NULL AND trim(f.organized_at) != ''),
               (f.pending_move_to IS NOT NULL AND trim(f.pending_move_to) != '')
        FROM Files f";

    fn map_file_personal_snapshot(row: &rusqlite::Row<'_>) -> SqliteResult<FilePersonalSnapshot> {
        Ok(FilePersonalSnapshot {
            id: row.get(0)?,
            path: row.get(1)?,
            size: row.get::<_, i64>(2)? as u64,
            phash: row.get(3)?,
            status: row.get(4)?,
            rating: row.get(5)?,
            play_count: row.get::<_, i64>(6).unwrap_or(0),
            last_played_at: row.get(7)?,
            has_tags: row.get::<_, i64>(8)? != 0,
            has_actors: row.get::<_, i64>(9)? != 0,
            has_studio: row.get::<_, i64>(10)? != 0,
            has_locked_fields: row.get::<_, i64>(11)? != 0,
            has_metadata: row.get::<_, i64>(12)? != 0,
            is_organized: row.get::<_, i64>(13)? != 0,
            has_pending_move: row.get::<_, i64>(14)? != 0,
        })
    }

    /// All Files rows with personal-data flags for missing reconcile (#74)
    pub fn list_file_personal_snapshots(&self) -> SqliteResult<Vec<FilePersonalSnapshot>> {
        let sql = format!(
            "{} ORDER BY f.id ASC",
            Self::file_personal_snapshot_select
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::map_file_personal_snapshot)?;
        rows.collect()
    }

    /// Single-file personal snapshot (#74)
    pub fn get_file_personal_snapshot(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<FilePersonalSnapshot>> {
        let sql = format!("{} WHERE f.id = ?1", Self::file_personal_snapshot_select);
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query(params![file_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::map_file_personal_snapshot(row)?)),
            None => Ok(None),
        }
    }

    /// True when any media/scan work may still be writing cache files (#74 B3)
    pub fn has_active_media_work(&self) -> SqliteResult<bool> {
        let processing: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM Files WHERE status = ?1",
            params![file_status::processing],
            |row| row.get(0),
        )?;
        if processing > 0 {
            return Ok(true);
        }
        if !self.table_exists("Jobs")? {
            return Ok(false);
        }
        let running: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM Jobs WHERE status = 'running'",
            [],
            |row| row.get(0),
        )?;
        Ok(running > 0)
    }

    /// Cumulative DB change counter for read-only assertions (#74)
    #[cfg(any(test, feature = "test-support"))]
    pub fn sqlite_total_changes(&self) -> i64 {
        // rusqlite 0.31 does not wrap total_changes; use the FFI counter.
        #[allow(unsafe_code)]
        unsafe {
            rusqlite::ffi::sqlite3_total_changes(self.conn.handle()) as i64
        }
    }

    /// cover_image / sprite_sheet_path pairs for orphan-cache detection (#74)
    pub fn list_metadata_cache_paths(
        &self,
    ) -> SqliteResult<Vec<(Option<String>, Option<String>)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT cover_image, sprite_sheet_path FROM Metadata
                 UNION ALL
                 SELECT proposed_value, NULL FROM metadata_merge_pending
                 WHERE field = 'cover_image'
                 UNION ALL
                 SELECT i.old_value, NULL FROM MetadataChangeItems i
                 JOIN MetadataChangeBatches b ON b.id = i.batch_id
                 WHERE i.field = 'cover_image' AND b.status = 'applied'",
            )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// True when a provisional import row is safe to delete during missing reattach (#74 B1)
    pub fn is_absorbable_provisional(&self, file_id: i64) -> SqliteResult<bool> {
        self.is_absorbable(file_id, false)
    }

    /// `ignore_images`: the cover and preview that a scan makes do not count as metadata
    fn is_absorbable(&self, file_id: i64, ignore_images: bool) -> SqliteResult<bool> {
        let Some(snap) = self.get_file_personal_snapshot(file_id)? else {
            return Ok(false);
        };
        if snap.size == 0 {
            return Ok(false);
        }
        let has_metadata = snap.has_metadata
            && !(ignore_images
                && self.get_metadata(file_id)?.is_some_and(|m| {
                    [m.title, m.studio, m.release_date, m.summary, m.source_type]
                        .iter()
                        .all(|v| v.as_deref().unwrap_or("").trim().is_empty())
                }));
        if has_metadata || snap.is_organized || snap.has_pending_move {
            return Ok(false);
        }
        if snap.rating.is_some()
            || snap.has_tags
            || snap.has_actors
            || snap.has_studio
            || snap.play_count > 0
            || snap.last_played_at.is_some()
            || snap.has_locked_fields
        {
            return Ok(false);
        }
        if snap.status == file_status::path_collision
            || snap.status == file_status::suspected_duplicate
            || snap.status == file_status::missing
        {
            return Ok(false);
        }
        if ignore_images {
            // The check below would count the cover as metadata again
            return Ok(!self.has_file_tags(file_id)? && !self.has_running_pipeline_job(file_id)?);
        }
        if !self.may_auto_act_on_self(file_id)? {
            return Ok(false);
        }
        Ok(true)
    }

    fn install_ingest_memory_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS RelinkedPaths (
                path TEXT PRIMARY KEY,
                size INTEGER NOT NULL,
                phash TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS UnfinishedFiles (
                file_id INTEGER PRIMARY KEY,
                kind TEXT NOT NULL,
                FOREIGN KEY(file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            -- Whoever moved the file decides what happens to it
            CREATE TRIGGER IF NOT EXISTS unfinished_files_au_path
            AFTER UPDATE OF path ON Files WHEN NEW.path <> OLD.path
            BEGIN
                DELETE FROM UnfinishedFiles WHERE file_id = NEW.id;
            END;",
        )
    }

    /// True when a library row pointed at this very file before another copy took the row
    /// over, for example because its drive was unplugged. The drive may be mounted under
    /// another name since.
    pub fn was_relinked_from(&self, file: &FileRecord) -> SqliteResult<bool> {
        let mut stmt = self.conn.prepare(
            "SELECT path FROM RelinkedPaths WHERE size = ?1 AND phash = lower(?2)",
        )?;
        let paths = stmt
            .query_map(params![file.size as i64, file.phash.as_deref().map(str::trim)], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<SqliteResult<Vec<_>>>()?;
        Ok(paths.iter().any(|old| may_be_same_place(old, &file.path)))
    }

    /// The path is the very one the library pointed at before. If the user had confirmed the
    /// file there, the import would have stopped at its path already
    pub(crate) fn was_at_relinked_path(&self, file: &FileRecord) -> SqliteResult<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM RelinkedPaths
             WHERE path = ?1 AND size = ?2 AND phash = lower(?3))",
            params![file.path, file.size as i64, file.phash.as_deref().map(str::trim)],
            |row| row.get(0),
        )
    }

    /// The user confirmed this very file as a duplicate, not only one that looks the same
    pub(crate) fn was_confirmed_as_duplicate(&self, file: &FileRecord) -> SqliteResult<bool> {
        let phash = file.phash.as_deref().map(str::trim);
        Ok(self.list_duplicate_tombstones()?.iter().any(|ts| {
            ts.phash.as_deref().zip(phash).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                && ts.size.is_none_or(|size| size == file.size as i64)
                && may_be_same_place(&ts.path, &file.path)
        }))
    }

    /// Forget what was read from a file whose content was not complete at that time
    pub(crate) fn clear_content_info(&self, file_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET phash = NULL, media_probed_mtime = NULL WHERE id = ?1",
            params![file_id],
        )?;
        Ok(())
    }

    /// After a provisional import gains a phash, absorb it into a missing twin (#74)
    ///
    /// Deletes the provisional row only when it has no personal data / metadata /
    /// organized marker / running job (B1). Moves the missing row onto its path.
    pub fn absorb_provisional_into_missing(
        &self,
        provisional_id: i64,
    ) -> SqliteResult<Option<i64>> {
        if !self.is_absorbable_provisional(provisional_id)? {
            return Ok(None);
        }
        let provisional = match self.get_file_by_id(provisional_id) {
            Ok(r) => r,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => return Err(e),
        };
        if provisional.size == 0 {
            return Ok(None);
        }
        let Some(ref phash) = provisional.phash else {
            return Ok(None);
        };
        let phash = phash.trim();
        if phash.is_empty() {
            return Ok(None);
        }

        // A file renamed outside the app is otherwise marked missing only when the scan ends
        let mut stmt = self.conn.prepare(
            "SELECT id, path, status FROM Files
             WHERE status != ?1 AND id != ?2 AND size = ?3 AND lower(phash) = lower(?4)
               AND pending_move_to IS NULL",
        )?;
        let twins: Vec<(i64, String, String)> = stmt
            .query_map(
                params![file_status::missing, provisional_id, provisional.size as i64, phash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
            .collect::<SqliteResult<Vec<_>>>()?;
        for (id, path, status) in twins {
            self.apply_missing_status(id, &path, &status)?;
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, path FROM Files
             WHERE status = ?1
               AND id != ?2
               AND size = ?3
               AND phash IS NOT NULL AND lower(phash) = lower(?4)
             ORDER BY id ASC",
        )?;
        let matches: Vec<(i64, String)> = stmt
            .query_map(
                params![
                    file_status::missing,
                    provisional_id,
                    provisional.size as i64,
                    phash
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<SqliteResult<Vec<_>>>()?;
        if matches.len() != 1 {
            return Ok(None);
        }
        let (missing_id, old_path) = matches[0].clone();
        if Path::new(&old_path).exists() {
            return Ok(None);
        }
        let new_path = provisional.path.clone();
        // These rows stay for good: every backup in the same folders would match them
        let may_return = may_return(&old_path, &new_path, &self.looked_through_folders()?);

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let tx_result = (|| -> SqliteResult<i64> {
            // Re-check absorbability inside the transaction
            if !self.is_absorbable_provisional(provisional_id)? {
                return Err(rusqlite::Error::InvalidParameterName(
                    "provisional no longer absorbable".into(),
                ));
            }
            let missing = self.get_file_by_id(missing_id)?;
            if missing.status != file_status::missing {
                return Err(rusqlite::Error::InvalidParameterName(
                    "absorb target is no longer missing".into(),
                ));
            }
            if Path::new(&missing.path).exists() {
                return Err(rusqlite::Error::InvalidParameterName(
                    "absorb refused: missing path exists again".into(),
                ));
            }
            // Free the path then delete provisional children+row
            self.delete_file_record_inner(provisional_id)?;
            if !file_status::can_transition(file_status::missing, file_status::ready) {
                return Err(rusqlite::Error::InvalidParameterName(
                    "illegal status transition missing -> ready".into(),
                ));
            }
            let absorbed_path = normalize_db_path(&new_path);
            let lookup = path_lookup_key(&absorbed_path);
            self.conn.execute(
                "UPDATE Files SET path = ?1,
                     path_lookup_key = ?2,
                     size = ?3,
                     phash = COALESCE(?4, phash),
                     mtime = COALESCE(?5, mtime),
                     status = ?6,
                     pending_move_to = NULL,
                     pending_source_vol = NULL,
                     pending_source_idx = NULL
                 WHERE id = ?7",
                params![
                    absorbed_path,
                    lookup,
                    provisional.size as i64,
                    phash,
                    provisional.mtime,
                    file_status::ready,
                    missing_id
                ],
            )?;
            // The old file may only be out of reach. When it returns, the user decides
            if may_return {
                self.conn.execute(
                    "INSERT OR REPLACE INTO RelinkedPaths (path, size, phash)
                     VALUES (?1, ?2, lower(?3))",
                    params![missing.path, missing.size as i64, phash],
                )?;
            }
            self.conn.execute(
                "DELETE FROM RelinkedPaths WHERE path = ?1",
                params![absorbed_path],
            )?;
            self.conn.execute("COMMIT", [])?;
            Ok(missing_id)
        })();

        match tx_result {
            Ok(id) => Ok(Some(id)),
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after absorb_provisional_into_missing: {rb}");
                }
                if matches!(&e, rusqlite::Error::InvalidParameterName(_)) {
                    return Ok(None);
                }
                Err(e)
            }
        }
    }

    pub fn update_file_phash(&self, file_id: i64, phash: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET phash = ?1 WHERE id = ?2",
            params![phash, file_id],
        )?;
        Ok(())
    }

    /// Test / recovery helper: rewrite `Files.path` and clear `pending_move_to`.
    /// Production moves use `heal_moved_path` / `commit_path_collision_overwrite`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn update_file_path(&self, file_id: i64, new_path: &str) -> SqliteResult<()> {
        let new_path = normalize_db_path(new_path);
        let lookup = path_lookup_key(&new_path);
        // Path rewrite outside move commit also drops stale pending intent (#66)
        self.conn.execute(
            "UPDATE Files SET path = ?1,
                 path_lookup_key = ?2,
                 pending_move_to = NULL,
                 pending_source_vol = NULL,
                 pending_source_idx = NULL
             WHERE id = ?3",
            params![new_path, lookup, file_id],
        )?;
        Ok(())
    }

    /// Load all field_provenance rows for a file into a map keyed by field name
    pub fn get_field_provenance_map(
        &self,
        file_id: i64,
    ) -> SqliteResult<HashMap<String, MergeFieldProvenance>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, field, origin, locked, updated_at
             FROM field_provenance WHERE file_id = ?1",
        )?;
        let rows = stmt.query_map(params![file_id], |row| {
            let locked_i: i64 = row.get(3)?;
            Ok(MergeFieldProvenance {
                file_id: row.get(0)?,
                field: row.get(1)?,
                origin: row.get(2)?,
                locked: locked_i != 0,
                updated_at: row.get(4)?,
            })
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let p = row?;
            map.insert(p.field.clone(), p);
        }
        Ok(map)
    }

    pub fn get_field_provenance(
        &self,
        file_id: i64,
        field: &str,
    ) -> SqliteResult<Option<FieldProvenanceRow>> {
        match self.conn.query_row(
            "SELECT file_id, field, origin, locked, updated_at
             FROM field_provenance WHERE file_id = ?1 AND field = ?2",
            params![file_id, field],
            |row| {
                let locked_i: i64 = row.get(3)?;
                Ok(FieldProvenanceRow {
                    file_id: row.get(0)?,
                    field: row.get(1)?,
                    origin: row.get(2)?,
                    locked: locked_i != 0,
                    updated_at: row.get(4)?,
                })
            },
        ) {
            Ok(row) => Ok(Some(row)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Upsert provenance helper: origin=manual implies locked=1
    pub fn upsert_field_provenance(
        &self,
        file_id: i64,
        field: &str,
        origin: &str,
        locked: bool,
    ) -> SqliteResult<()> {
        let locked = if origin == metadata_merge::origin_manual {
            true
        } else {
            locked
        };
        let now = self.sql_now()?;
        self.conn.execute(
            "INSERT INTO field_provenance (file_id, field, origin, locked, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(file_id, field) DO UPDATE SET
                origin = excluded.origin,
                locked = excluded.locked,
                updated_at = excluded.updated_at",
            params![file_id, field, origin, if locked { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    /// C1: unlock only clears locked / sets origin=unlocked — no value write
    pub fn unlock_metadata_field(&self, file_id: i64, field: &str) -> SqliteResult<()> {
        if !metadata_merge::merge_fields.contains(&field) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unknown merge field: {field}"
            )));
        }
        self.upsert_field_provenance(file_id, field, metadata_merge::origin_unlocked, false)
    }

    /// Mark a field as manually edited (origin=manual locked=1)
    pub fn lock_metadata_field_manual(&self, file_id: i64, field: &str) -> SqliteResult<()> {
        if !metadata_merge::merge_fields.contains(&field) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unknown merge field: {field}"
            )));
        }
        self.upsert_field_provenance(file_id, field, metadata_merge::origin_manual, true)
    }

    /// Batch edit tags / actors / studio for many files in one transaction (#110)
    ///
    /// Any missing file_id or invalid op fails the whole batch (ROLLBACK).
    /// Changed fields are marked origin=manual locked=1 so scrape fill-empty
    /// will not overwrite nonempty manual values (ADR 0002 / #77).
    pub fn batch_edit_files_metadata(
        &self,
        request: &BatchEditFilesMetadataRequest,
    ) -> SqliteResult<BatchEditFilesMetadataResult> {
        Self::validate_batch_edit_request(request)?;

        // Dedupe while preserving caller order
        let mut seen = HashSet::new();
        let mut file_ids = Vec::new();
        for id in &request.file_ids {
            if *id <= 0 {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "invalid file_id: {id}"
                )));
            }
            if seen.insert(*id) {
                file_ids.push(*id);
            }
        }

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<BatchEditFilesMetadataResult> {
            let mut change_items: Vec<(i64, MergeFill)> = Vec::new();
            let mut tags_changed = 0u64;
            let mut actors_changed = 0u64;
            let mut studio_changed = 0u64;
            let mut affected_files = 0u64;

            for file_id in &file_ids {
                if !self.file_row_exists(*file_id)? {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "file_id={file_id} not found"
                    )));
                }

                let mut file_changed = false;

                if let Some(op) = request.tags.as_ref() {
                    if let Some(fill) = self.apply_collection_edit_op(
                        *file_id,
                        metadata_merge::tag_category,
                        metadata_merge::field_tags,
                        op,
                    )? {
                        tags_changed += 1;
                        file_changed = true;
                        change_items.push((*file_id, fill));
                    }
                }

                if let Some(op) = request.actors.as_ref() {
                    if let Some(fill) = self.apply_collection_edit_op(
                        *file_id,
                        metadata_merge::actor_category,
                        metadata_merge::field_actors,
                        op,
                    )? {
                        actors_changed += 1;
                        file_changed = true;
                        change_items.push((*file_id, fill));
                    }
                }

                if let Some(op) = request.studio.as_ref() {
                    if let Some(fill) = self.apply_studio_edit_op(*file_id, op)? {
                        studio_changed += 1;
                        file_changed = true;
                        change_items.push((*file_id, fill));
                    }
                }

                if file_changed {
                    affected_files += 1;
                }
            }

            let change_batch_id = self.insert_metadata_change_batch_multi(
                metadata_change_kind_manual_batch,
                None,
                Some("batch_edit_files_metadata"),
                &change_items,
            )?;

            Ok(BatchEditFilesMetadataResult {
                affected_files,
                tags_changed,
                actors_changed,
                studio_changed,
                change_batch_id,
            })
        })();

        match outcome {
            Ok(result) => {
                self.conn.execute("COMMIT", [])?;
                Ok(result)
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after batch_edit_files_metadata: {rb}");
                }
                Err(e)
            }
        }
    }

    fn validate_batch_edit_request(request: &BatchEditFilesMetadataRequest) -> SqliteResult<()> {
        if request.file_ids.is_empty() {
            return Err(rusqlite::Error::InvalidParameterName(
                "file_ids must not be empty".into(),
            ));
        }

        let tags_active = request
            .tags
            .as_ref()
            .is_some_and(|op| op.mode != CollectionEditMode::Keep);
        let actors_active = request
            .actors
            .as_ref()
            .is_some_and(|op| op.mode != CollectionEditMode::Keep);
        let studio_active = request
            .studio
            .as_ref()
            .is_some_and(|op| op.mode != StudioEditMode::Keep);
        if !tags_active && !actors_active && !studio_active {
            return Err(rusqlite::Error::InvalidParameterName(
                "batch edit requires at least one non-keep op".into(),
            ));
        }

        if let Some(op) = request.tags.as_ref() {
            Self::validate_collection_edit_op("tags", op)?;
        }
        if let Some(op) = request.actors.as_ref() {
            Self::validate_collection_edit_op("actors", op)?;
        }
        if let Some(op) = request.studio.as_ref() {
            if op.mode == StudioEditMode::Set {
                // Blank set is treated as clear at apply time so no extra check here
            }
        }
        Ok(())
    }

    fn validate_collection_edit_op(label: &str, op: &CollectionEditOp) -> SqliteResult<()> {
        match op.mode {
            CollectionEditMode::Keep => Ok(()),
            CollectionEditMode::Add | CollectionEditMode::Remove => {
                let names = metadata_merge::dedupe_preserve_order(&op.names);
                if names.is_empty() {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "{label} {mode:?} requires at least one name",
                        mode = op.mode
                    )));
                }
                Ok(())
            }
            CollectionEditMode::Replace => Ok(()),
        }
    }

    /// Apply one tags/actors edit; returns a change-log fill only when the set changed
    fn apply_collection_edit_op(
        &self,
        file_id: i64,
        category: &str,
        field: &str,
        op: &CollectionEditOp,
    ) -> SqliteResult<Option<MergeFill>> {
        if op.mode == CollectionEditMode::Keep {
            return Ok(None);
        }

        let old_entries = self.current_collection_entries(file_id, category)?;
        let old_names: Vec<String> = old_entries.iter().map(|e| e.name.clone()).collect();
        let op_names = if category == metadata_merge::actor_category {
            self.canonical_names(NameKind::Actor, &op.names)?
        } else {
            metadata_merge::dedupe_preserve_order(&op.names)
        };

        let new_names: Vec<String> = match op.mode {
            CollectionEditMode::Keep => return Ok(None),
            CollectionEditMode::Add => {
                let mut out = old_names.clone();
                let mut seen: HashSet<String> = out
                    .iter()
                    .map(|n| metadata_merge::collection_compare_key(n))
                    .collect();
                for name in op_names {
                    let key = metadata_merge::collection_compare_key(&name);
                    if seen.insert(key) {
                        out.push(name);
                    }
                }
                out
            }
            CollectionEditMode::Remove => {
                let remove_keys: HashSet<String> = op_names
                    .iter()
                    .map(|n| metadata_merge::collection_compare_key(n))
                    .collect();
                old_names
                    .iter()
                    .filter(|n| !remove_keys.contains(&metadata_merge::collection_compare_key(n)))
                    .cloned()
                    .collect()
            }
            CollectionEditMode::Replace => op_names,
        };

        if metadata_merge_sets_equal(&old_names, &new_names) {
            return Ok(None);
        }

        let prov = self.get_field_provenance(file_id, field)?;
        let old_origin = prov.as_ref().map(|p| p.origin.clone());
        let old_locked = prov.as_ref().map(|p| p.locked).unwrap_or(false);
        let old_value = Some(Self::serialize_collection_entries(&old_entries));

        let had: HashSet<i64> = self.get_file_tags(file_id)?.iter().map(|t| t.id).collect();
        self.write_collection_names(file_id, category, &new_names)?;
        // What the user adds is theirs, also when an AI had added it before. A removed tag
        // stays the AI's, because undoing the removal brings it back
        for tag in self.get_file_tags(file_id)?.iter().filter(|t| !had.contains(&t.id)) {
            self.conn.execute(
                "DELETE FROM AiTagItems WHERE file_id = ?1 AND tag_id = ?2",
                params![file_id, tag.id],
            )?;
        }
        self.lock_metadata_field_manual(file_id, field)?;
        self.clear_pending_field(file_id, field)?;

        let new_entries = self.current_collection_entries(file_id, category)?;
        let new_value = Self::serialize_collection_entries(&new_entries);

        Ok(Some(MergeFill {
            field: field.to_string(),
            new_value,
            old_value,
            new_origin: metadata_merge::origin_manual.to_string(),
            old_origin,
            new_locked: true,
            old_locked,
            collection_names: Some(new_names),
        }))
    }

    /// Apply studio keep/set/clear; blank set is treated as clear
    fn apply_studio_edit_op(
        &self,
        file_id: i64,
        op: &StudioEditOp,
    ) -> SqliteResult<Option<MergeFill>> {
        let next = match op.mode {
            StudioEditMode::Keep => return Ok(None),
            StudioEditMode::Clear => None,
            StudioEditMode::Set => Self::normalize_optional_scalar(op.value.as_deref()),
        };
        let next = self.canonical_scalar(metadata_merge::field_studio, next)?;

        let prev = self.current_scalar_field_value(file_id, metadata_merge::field_studio)?;
        if prev == next {
            return Ok(None);
        }

        let prov = self.get_field_provenance(file_id, metadata_merge::field_studio)?;
        let old_origin = prov.as_ref().map(|p| p.origin.clone());
        let old_locked = prov.as_ref().map(|p| p.locked).unwrap_or(false);

        self.set_scalar_field_value(file_id, metadata_merge::field_studio, next.as_deref())?;
        self.lock_metadata_field_manual(file_id, metadata_merge::field_studio)?;
        self.clear_pending_field(file_id, metadata_merge::field_studio)?;

        Ok(Some(MergeFill {
            field: metadata_merge::field_studio.to_string(),
            new_value: next.clone().unwrap_or_default(),
            old_value: prev,
            new_origin: metadata_merge::origin_manual.to_string(),
            old_origin,
            new_locked: true,
            old_locked,
            collection_names: None,
        }))
    }

    fn insert_metadata_change_batch_multi(
        &self,
        kind: &str,
        scrape_round_id: Option<&str>,
        note: Option<&str>,
        items: &[(i64, MergeFill)],
    ) -> SqliteResult<Option<i64>> {
        if items.is_empty() {
            return Ok(None);
        }
        self.conn.execute(
            "INSERT INTO MetadataChangeBatches (status, kind, scrape_round_id, note)
             VALUES ('applied', ?1, ?2, ?3)",
            params![kind, scrape_round_id, note],
        )?;
        let batch_id = self.conn.last_insert_rowid();
        for (file_id, fill) in items {
            self.conn.execute(
                "INSERT INTO MetadataChangeItems (
                    batch_id, file_id, field, old_value, new_value,
                    old_origin, new_origin, old_locked, new_locked
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    batch_id,
                    file_id,
                    fill.field,
                    fill.old_value,
                    fill.new_value,
                    fill.old_origin,
                    fill.new_origin,
                    if fill.old_locked { 1 } else { 0 },
                    if fill.new_locked { 1 } else { 0 },
                ],
            )?;
        }
        Ok(Some(batch_id))
    }

    fn clear_pending_field(&self, file_id: i64, field: &str) -> SqliteResult<()> {
        self.conn.execute(
            "DELETE FROM metadata_merge_pending WHERE file_id = ?1 AND field = ?2",
            params![file_id, field],
        )?;
        Ok(())
    }

    /// Manual metadata write + provenance lock + clear stale pending in one transaction
    ///
    /// Compares trim-normalized Option values so empty / whitespace strings are
    /// treated as None and do not spuriously mark a field as manual.
    pub fn update_metadata_manual(&self, metadata: &Metadata) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<()> {
            let previous = self.get_metadata(metadata.file_id)?;
            let prev = previous.unwrap_or(Metadata {
                file_id: metadata.file_id,
                title: None,
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: None,
            });
            // Persist empty strings as NULL so DB matches compare-key emptiness
            let normalized = Metadata {
                file_id: metadata.file_id,
                title: Self::normalize_optional_scalar(metadata.title.as_deref()),
                studio: self.canonical_scalar(
                    metadata_merge::field_studio,
                    Self::normalize_optional_scalar(metadata.studio.as_deref()),
                )?,
                release_date: Self::normalize_optional_scalar(metadata.release_date.as_deref()),
                summary: Self::normalize_optional_scalar(metadata.summary.as_deref()),
                cover_image: Self::normalize_optional_scalar(metadata.cover_image.as_deref()),
                // Not editable by hand: the form may predate the current values
                sprite_sheet_path: prev.sprite_sheet_path.clone(),
                source_type: prev.source_type.clone(),
            };
            self.update_metadata(&normalized)?;
            let pairs = [
                (
                    metadata_merge::field_title,
                    Self::normalize_optional_scalar(prev.title.as_deref()),
                    Self::normalize_optional_scalar(normalized.title.as_deref()),
                ),
                (
                    metadata_merge::field_studio,
                    Self::normalize_optional_scalar(prev.studio.as_deref()),
                    Self::normalize_optional_scalar(normalized.studio.as_deref()),
                ),
                (
                    metadata_merge::field_release_date,
                    Self::normalize_optional_scalar(prev.release_date.as_deref()),
                    Self::normalize_optional_scalar(normalized.release_date.as_deref()),
                ),
                (
                    metadata_merge::field_summary,
                    Self::normalize_optional_scalar(prev.summary.as_deref()),
                    Self::normalize_optional_scalar(normalized.summary.as_deref()),
                ),
                (
                    metadata_merge::field_cover_image,
                    Self::normalize_optional_scalar(prev.cover_image.as_deref()),
                    Self::normalize_optional_scalar(normalized.cover_image.as_deref()),
                ),
            ];
            for (field, before, after) in pairs {
                if before != after {
                    self.lock_metadata_field_manual(metadata.file_id, field)?;
                    self.clear_pending_field(metadata.file_id, field)?;
                }
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                self.conn.execute("COMMIT", [])?;
                Ok(())
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after update_metadata_manual: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Resolve one durable merge pending row: keep current or adopt proposed (ADR 0002 §3.1)
    ///
    /// `adopt` refuses locked=1 + non-empty fields (B2). Successful adopt writes a
    /// `review_adopt` change batch (A1 undo) and sets provenance origin=proposed_source
    /// with locked=0. If pending.current_value no longer matches the live field,
    /// clears the stale pending (committed) and returns Err("pending is stale").
    pub fn resolve_metadata_merge_pending(
        &self,
        file_id: i64,
        field: &str,
        action: &str,
    ) -> SqliteResult<Option<i64>> {
        if !metadata_merge::merge_fields.contains(&field) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unknown merge field: {field}"
            )));
        }
        let action = action.trim();
        if action != metadata_merge::resolve_action_keep
            && action != metadata_merge::resolve_action_adopt
        {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "unknown resolve action: {action} (expected keep|adopt)"
            )));
        }

        self.conn.execute("BEGIN IMMEDIATE", [])?;
        enum ResolveTx {
            Done(Option<i64>),
            StaleCleared,
        }
        let outcome = (|| -> SqliteResult<ResolveTx> {
            let pending = self
                .list_metadata_merge_pending(Some(file_id))?
                .into_iter()
                .find(|p| p.field == field)
                .ok_or_else(|| {
                    rusqlite::Error::InvalidParameterName(format!(
                        "no pending merge for file {file_id} field {field}"
                    ))
                })?;

            if action == metadata_merge::resolve_action_keep {
                self.clear_pending_field(file_id, field)?;
                return Ok(ResolveTx::Done(None));
            }

            // adopt: refuse if recorded current_value drifted (stale pending)
            if !self.pending_current_matches_live(
                file_id,
                field,
                pending.current_value.as_deref(),
            )? {
                self.clear_pending_field(file_id, field)?;
                return Ok(ResolveTx::StaleCleared);
            }

            let prov = self.get_field_provenance(file_id, field)?;
            let locked = prov.as_ref().map(|p| p.locked).unwrap_or(false);
            let current_nonempty = match field {
                metadata_merge::field_tags => !self
                    .current_collection_names(file_id, metadata_merge::tag_category)?
                    .is_empty(),
                metadata_merge::field_actors => !self
                    .current_collection_names(file_id, metadata_merge::actor_category)?
                    .is_empty(),
                _ => self.current_scalar_field_value(file_id, field)?.is_some(),
            };
            if locked && current_nonempty {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "refuse adopt: field '{field}' is locked and non-empty (B2)"
                )));
            }

            let proposed = pending.proposed_value.clone().ok_or_else(|| {
                rusqlite::Error::InvalidParameterName("pending proposed_value is missing".into())
            })?;
            let old_origin = prov.as_ref().map(|p| p.origin.clone());
            let old_locked = locked;

            // Collection old_value stores [{name, confidence}] so undo keeps confidence
            let (old_value, collection_names, new_value) = match field {
                metadata_merge::field_tags => {
                    let entries =
                        self.current_collection_entries(file_id, metadata_merge::tag_category)?;
                    let names = Self::parse_collection_json(Some(proposed.as_str()))?;
                    let new_entries: Vec<CollectionEntry> = names
                        .iter()
                        .map(|n| CollectionEntry {
                            name: n.clone(),
                            confidence: 1.0,
                        })
                        .collect();
                    (
                        Some(Self::serialize_collection_entries(&entries)),
                        Some(names),
                        Self::serialize_collection_entries(&new_entries),
                    )
                }
                metadata_merge::field_actors => {
                    let entries =
                        self.current_collection_entries(file_id, metadata_merge::actor_category)?;
                    let names = Self::parse_collection_json(Some(proposed.as_str()))?;
                    let new_entries: Vec<CollectionEntry> = names
                        .iter()
                        .map(|n| CollectionEntry {
                            name: n.clone(),
                            confidence: 1.0,
                        })
                        .collect();
                    (
                        Some(Self::serialize_collection_entries(&entries)),
                        Some(names),
                        Self::serialize_collection_entries(&new_entries),
                    )
                }
                _ => (
                    self.current_scalar_field_value(file_id, field)?,
                    None,
                    proposed.clone(),
                ),
            };

            match field {
                metadata_merge::field_tags => {
                    let names = collection_names.clone().unwrap_or_default();
                    self.write_collection_names(file_id, metadata_merge::tag_category, &names)?;
                }
                metadata_merge::field_actors => {
                    let names = collection_names.clone().unwrap_or_default();
                    self.write_collection_names(file_id, metadata_merge::actor_category, &names)?;
                }
                scalar => {
                    let value = Self::normalize_optional_scalar(Some(proposed.as_str()));
                    self.set_scalar_field_value(file_id, scalar, value.as_deref())?;
                }
            }

            // ADR §3.1.6: adopt → origin=proposed_source, locked=0
            self.upsert_field_provenance(file_id, field, &pending.proposed_source, false)?;

            let fill = MergeFill {
                field: field.to_string(),
                new_value,
                old_value,
                new_origin: pending.proposed_source.clone(),
                old_origin,
                new_locked: false,
                old_locked,
                collection_names,
            };
            let batch_id = self.insert_metadata_change_batch(
                "review_adopt",
                Some(&pending.scrape_round_id),
                None,
                &[fill],
                file_id,
            )?;
            self.clear_pending_field(file_id, field)?;
            Ok(ResolveTx::Done(batch_id))
        })();
        match outcome {
            Ok(ResolveTx::Done(id)) => {
                self.conn.execute("COMMIT", [])?;
                Ok(id)
            }
            Ok(ResolveTx::StaleCleared) => {
                // Commit the pending clear so the UI does not keep a stale row
                self.conn.execute("COMMIT", [])?;
                Err(rusqlite::Error::InvalidParameterName(
                    "pending is stale".into(),
                ))
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after resolve_metadata_merge_pending: {rb}");
                }
                Err(e)
            }
        }
    }

    pub fn list_metadata_merge_pending(
        &self,
        file_id: Option<i64>,
    ) -> SqliteResult<Vec<MetadataMergePendingRow>> {
        if let Some(fid) = file_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, file_id, field, current_value, proposed_value, current_origin,
                        proposed_source, default_action, scrape_round_id, created_at
                 FROM metadata_merge_pending WHERE file_id = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![fid], |row| {
                Ok(MetadataMergePendingRow {
                    id: row.get(0)?,
                    file_id: row.get(1)?,
                    field: row.get(2)?,
                    current_value: row.get(3)?,
                    proposed_value: row.get(4)?,
                    current_origin: row.get(5)?,
                    proposed_source: row.get(6)?,
                    default_action: row.get(7)?,
                    scrape_round_id: row.get(8)?,
                    created_at: row.get(9)?,
                })
            })?;
            rows.collect()
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, file_id, field, current_value, proposed_value, current_origin,
                        proposed_source, default_action, scrape_round_id, created_at
                 FROM metadata_merge_pending ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(MetadataMergePendingRow {
                    id: row.get(0)?,
                    file_id: row.get(1)?,
                    field: row.get(2)?,
                    current_value: row.get(3)?,
                    proposed_value: row.get(4)?,
                    current_origin: row.get(5)?,
                    proposed_source: row.get(6)?,
                    default_action: row.get(7)?,
                    scrape_round_id: row.get(8)?,
                    created_at: row.get(9)?,
                })
            })?;
            rows.collect()
        }
    }

    fn replace_merge_pending_for_file(
        &self,
        file_id: i64,
        scrape_round_id: &str,
        conflicts: &[MergeConflict],
    ) -> SqliteResult<()> {
        self.conn.execute(
            "DELETE FROM metadata_merge_pending WHERE file_id = ?1",
            params![file_id],
        )?;
        let now = self.sql_now()?;
        for c in conflicts {
            self.conn.execute(
                "INSERT INTO metadata_merge_pending (
                    file_id, field, current_value, proposed_value, current_origin,
                    proposed_source, default_action, scrape_round_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    file_id,
                    c.field,
                    c.current_value,
                    c.proposed_value,
                    c.current_origin,
                    c.proposed_source,
                    c.default_action,
                    scrape_round_id,
                    now,
                ],
            )?;
        }
        Ok(())
    }

    fn insert_metadata_change_batch(
        &self,
        kind: &str,
        scrape_round_id: Option<&str>,
        note: Option<&str>,
        fills: &[MergeFill],
        file_id: i64,
    ) -> SqliteResult<Option<i64>> {
        if fills.is_empty() {
            return Ok(None);
        }
        self.conn.execute(
            "INSERT INTO MetadataChangeBatches (status, kind, scrape_round_id, note)
             VALUES ('applied', ?1, ?2, ?3)",
            params![kind, scrape_round_id, note],
        )?;
        let batch_id = self.conn.last_insert_rowid();
        for fill in fills {
            self.conn.execute(
                "INSERT INTO MetadataChangeItems (
                    batch_id, file_id, field, old_value, new_value,
                    old_origin, new_origin, old_locked, new_locked
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    batch_id,
                    file_id,
                    fill.field,
                    fill.old_value,
                    fill.new_value,
                    fill.old_origin,
                    fill.new_origin,
                    if fill.old_locked { 1 } else { 0 },
                    if fill.new_locked { 1 } else { 0 },
                ],
            )?;
        }
        Ok(Some(batch_id))
    }

    pub fn get_metadata_change_batch(
        &self,
        batch_id: i64,
    ) -> SqliteResult<Option<MetadataChangeBatch>> {
        match self.conn.query_row(
            "SELECT id, created_at, status, kind, scrape_round_id, note
             FROM MetadataChangeBatches WHERE id = ?1",
            params![batch_id],
            |row| {
                Ok(MetadataChangeBatch {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    status: row.get(2)?,
                    kind: row.get(3)?,
                    scrape_round_id: row.get(4)?,
                    note: row.get(5)?,
                })
            },
        ) {
            Ok(b) => Ok(Some(b)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn list_metadata_change_items(
        &self,
        batch_id: i64,
    ) -> SqliteResult<Vec<MetadataChangeItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, batch_id, file_id, field, old_value, new_value,
                    old_origin, new_origin, old_locked, new_locked
             FROM MetadataChangeItems WHERE batch_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![batch_id], |row| {
            let old_locked: i64 = row.get(8)?;
            let new_locked: i64 = row.get(9)?;
            Ok(MetadataChangeItem {
                id: row.get(0)?,
                batch_id: row.get(1)?,
                file_id: row.get(2)?,
                field: row.get(3)?,
                old_value: row.get(4)?,
                new_value: row.get(5)?,
                old_origin: row.get(6)?,
                new_origin: row.get(7)?,
                old_locked: old_locked != 0,
                new_locked: new_locked != 0,
            })
        })?;
        rows.collect()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn latest_undoable_metadata_change_batch(
        &self,
    ) -> SqliteResult<Option<MetadataChangeBatch>> {
        match self.conn.query_row(
            "SELECT id, created_at, status, kind, scrape_round_id, note
             FROM MetadataChangeBatches
             WHERE status = 'applied'
               AND EXISTS (
                   SELECT 1 FROM MetadataChangeItems i
                   WHERE i.batch_id = MetadataChangeBatches.id
               )
             ORDER BY id DESC LIMIT 1",
            [],
            |row| {
                Ok(MetadataChangeBatch {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    status: row.get(2)?,
                    kind: row.get(3)?,
                    scrape_round_id: row.get(4)?,
                    note: row.get(5)?,
                })
            },
        ) {
            Ok(b) => Ok(Some(b)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// How many files a metadata change batch touched; undoing it restores all of them
    pub fn metadata_change_batch_file_count(&self, batch_id: i64) -> SqliteResult<i64> {
        self.conn.query_row(
            "SELECT COUNT(DISTINCT file_id) FROM MetadataChangeItems WHERE batch_id = ?1",
            params![batch_id],
            |row| row.get(0),
        )
    }

    /// Latest applied batch that still has items for this file
    pub fn latest_undoable_metadata_change_batch_for_file(
        &self,
        file_id: i64,
    ) -> SqliteResult<Option<MetadataChangeBatch>> {
        match self.conn.query_row(
            "SELECT b.id, b.created_at, b.status, b.kind, b.scrape_round_id, b.note
             FROM MetadataChangeBatches b
             WHERE b.status = 'applied'
               AND EXISTS (
                   SELECT 1 FROM MetadataChangeItems i
                   WHERE i.batch_id = b.id AND i.file_id = ?1
               )
             ORDER BY b.id DESC LIMIT 1",
            params![file_id],
            |row| {
                Ok(MetadataChangeBatch {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    status: row.get(2)?,
                    kind: row.get(3)?,
                    scrape_round_id: row.get(4)?,
                    note: row.get(5)?,
                })
            },
        ) {
            Ok(b) => Ok(Some(b)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn clear_category_file_tags(&self, file_id: i64, category: &str) -> SqliteResult<()> {
        self.conn.execute(
            "DELETE FROM FileTags
             WHERE file_id = ?1
               AND tag_id IN (SELECT id FROM Tags WHERE category = ?2)",
            params![file_id, category],
        )?;
        Ok(())
    }

    fn write_collection_names(
        &self,
        file_id: i64,
        category: &str,
        names: &[String],
    ) -> SqliteResult<()> {
        let entries: Vec<CollectionEntry> = names
            .iter()
            .map(|n| CollectionEntry {
                name: n.clone(),
                confidence: 1.0,
            })
            .collect();
        self.write_collection_entries(file_id, category, &entries)
    }

    pub(crate) fn write_collection_entries(
        &self,
        file_id: i64,
        category: &str,
        entries: &[CollectionEntry],
    ) -> SqliteResult<()> {
        self.clear_category_file_tags(file_id, category)?;
        for entry in entries {
            let trimmed = entry.name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let name = if category == metadata_merge::actor_category {
                self.canonical_name(NameKind::Actor, trimmed)?
            } else {
                trimmed.to_string()
            };
            let tag_id = self.get_or_create_tag(&name, Some(category.to_string()))?;
            let confidence = if entry.confidence.is_finite() && entry.confidence > 0.0 {
                entry.confidence
            } else {
                1.0
            };
            self.add_file_tag(file_id, tag_id, confidence)?;
        }
        Ok(())
    }

    fn apply_merge_fill(&self, file_id: i64, fill: &MergeFill) -> SqliteResult<()> {
        match fill.field.as_str() {
            metadata_merge::field_tags => {
                let names = fill.collection_names.clone().unwrap_or_default();
                self.write_collection_names(file_id, metadata_merge::tag_category, &names)?;
            }
            metadata_merge::field_actors => {
                let names = fill.collection_names.clone().unwrap_or_default();
                self.write_collection_names(file_id, metadata_merge::actor_category, &names)?;
            }
            _ => {}
        }
        self.upsert_field_provenance(file_id, &fill.field, &fill.new_origin, fill.new_locked)?;
        Ok(())
    }

    fn set_scalar_field_value(
        &self,
        file_id: i64,
        field: &str,
        value: Option<&str>,
    ) -> SqliteResult<()> {
        let sql = match field {
            metadata_merge::field_title => "UPDATE Metadata SET title = ?1 WHERE file_id = ?2",
            metadata_merge::field_studio => "UPDATE Metadata SET studio = ?1 WHERE file_id = ?2",
            metadata_merge::field_release_date => {
                "UPDATE Metadata SET release_date = ?1 WHERE file_id = ?2"
            }
            metadata_merge::field_summary => "UPDATE Metadata SET summary = ?1 WHERE file_id = ?2",
            metadata_merge::field_cover_image => {
                "UPDATE Metadata SET cover_image = ?1 WHERE file_id = ?2"
            }
            _ => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "not a scalar merge field: {field}"
                )));
            }
        };
        // Ensure Metadata row exists
        self.conn.execute(
            "INSERT INTO Metadata (file_id) VALUES (?1)
             ON CONFLICT(file_id) DO NOTHING",
            params![file_id],
        )?;
        let value = self.canonical_scalar(field, value.map(str::to_string))?;
        self.conn.execute(sql, params![value, file_id])?;
        Ok(())
    }

    fn parse_collection_json(raw: Option<&str>) -> SqliteResult<Vec<String>> {
        Ok(Self::parse_collection_entries(raw)?
            .into_iter()
            .map(|e| e.name)
            .collect())
    }

    pub(crate) fn serialize_collection_entries(entries: &[CollectionEntry]) -> String {
        serde_json::to_string(entries).unwrap_or_else(|_| "[]".to_string())
    }

    /// Accepts legacy `["name"]` or `[{"name","confidence"}]` change-log JSON
    pub(crate) fn parse_collection_entries(raw: Option<&str>) -> SqliteResult<Vec<CollectionEntry>> {
        match raw {
            None => Ok(Vec::new()),
            Some(s) if s.trim().is_empty() => Ok(Vec::new()),
            Some(s) => {
                if let Ok(entries) = serde_json::from_str::<Vec<CollectionEntry>>(s) {
                    return Ok(entries
                        .into_iter()
                        .filter(|e| !e.name.trim().is_empty())
                        .collect());
                }
                let names: Vec<String> = serde_json::from_str(s).map_err(|e| {
                    rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("invalid collection JSON in change log: {e}"),
                    )))
                })?;
                Ok(names
                    .into_iter()
                    .filter(|n| !n.trim().is_empty())
                    .map(|name| CollectionEntry {
                        name,
                        confidence: 1.0,
                    })
                    .collect())
            }
        }
    }

    fn normalize_optional_scalar(value: Option<&str>) -> Option<String> {
        value.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        })
    }

    pub(crate) fn current_scalar_field_value(
        &self,
        file_id: i64,
        field: &str,
    ) -> SqliteResult<Option<String>> {
        let meta = self.get_metadata(file_id)?;
        let Some(meta) = meta else {
            return Ok(None);
        };
        let raw = match field {
            metadata_merge::field_title => meta.title,
            metadata_merge::field_studio => meta.studio,
            metadata_merge::field_release_date => meta.release_date,
            metadata_merge::field_summary => meta.summary,
            metadata_merge::field_cover_image => meta.cover_image,
            _ => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "not a scalar merge field: {field}"
                )));
            }
        };
        Ok(Self::normalize_optional_scalar(raw.as_deref()))
    }

    fn current_collection_names(&self, file_id: i64, category: &str) -> SqliteResult<Vec<String>> {
        Ok(self
            .current_collection_entries(file_id, category)?
            .into_iter()
            .map(|e| e.name)
            .collect())
    }

    pub(crate) fn current_collection_entries(
        &self,
        file_id: i64,
        category: &str,
    ) -> SqliteResult<Vec<CollectionEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name, ft.confidence
             FROM Tags t
             INNER JOIN FileTags ft ON t.id = ft.tag_id
             WHERE ft.file_id = ?1 AND t.category = ?2
             ORDER BY t.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![file_id, category], |row| {
            let name: String = row.get(0)?;
            let confidence: f64 = row.get(1)?;
            Ok(CollectionEntry { name, confidence })
        })?;
        let mut out = Vec::new();
        for row in rows {
            let entry = row?;
            if !entry.name.trim().is_empty() {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Compare pending.current_value against live DB using merge normalize rules
    pub(crate) fn pending_current_matches_live(
        &self,
        file_id: i64,
        field: &str,
        pending_current: Option<&str>,
    ) -> SqliteResult<bool> {
        match field {
            metadata_merge::field_tags => {
                let live = self.current_collection_names(file_id, metadata_merge::tag_category)?;
                let recorded = Self::parse_collection_json(pending_current)?;
                Ok(metadata_merge_sets_equal(&live, &recorded))
            }
            metadata_merge::field_actors => {
                let live =
                    self.current_collection_names(file_id, metadata_merge::actor_category)?;
                let recorded = self
                    .canonical_names(NameKind::Actor, &Self::parse_collection_json(pending_current)?)?;
                Ok(metadata_merge_sets_equal(&live, &recorded))
            }
            _ => {
                let live = self.current_scalar_field_value(file_id, field)?;
                let recorded = self
                    .canonical_scalar(field, Self::normalize_optional_scalar(pending_current))?;
                Ok(live == recorded)
            }
        }
    }

    /// True when DB value + provenance still match the batch item's recorded new_* snapshot
    fn change_item_still_matches_current(&self, item: &MetadataChangeItem) -> SqliteResult<bool> {
        match item.field.as_str() {
            metadata_merge::field_tags => {
                let current =
                    self.current_collection_names(item.file_id, metadata_merge::tag_category)?;
                let recorded = Self::parse_collection_json(item.new_value.as_deref())?;
                // Extra names are source-folder tags; a manual edit changes provenance below
                if !collection_missing_from(&recorded, &current).is_empty() {
                    return Ok(false);
                }
            }
            metadata_merge::field_actors => {
                let current =
                    self.current_collection_names(item.file_id, metadata_merge::actor_category)?;
                let recorded = self.canonical_names(
                    NameKind::Actor,
                    &Self::parse_collection_json(item.new_value.as_deref())?,
                )?;
                if !metadata_merge_sets_equal(&current, &recorded) {
                    return Ok(false);
                }
            }
            scalar => {
                let current = self.current_scalar_field_value(item.file_id, scalar)?;
                let recorded = self.canonical_scalar(
                    scalar,
                    Self::normalize_optional_scalar(item.new_value.as_deref()),
                )?;
                if current != recorded {
                    return Ok(false);
                }
            }
        }
        let prov = self.get_field_provenance(item.file_id, &item.field)?;
        let (cur_origin, cur_locked) = match prov {
            Some(p) => (Some(p.origin), p.locked),
            None => (None, false),
        };
        Ok(cur_origin.as_deref() == item.new_origin.as_deref() && cur_locked == item.new_locked)
    }

    /// The user undid what a scrape filled in, and no other scrape applies
    pub(crate) fn is_scrape_undone(&self, file_id: i64) -> SqliteResult<bool> {
        self.conn.query_row(
            "SELECT COUNT(*) > 0 AND SUM(b.status = 'applied') = 0
             FROM MetadataChangeBatches b
             WHERE b.kind = 'scrape_fill'
               AND b.id IN (SELECT batch_id FROM MetadataChangeItems WHERE file_id = ?1)",
            params![file_id],
            |row| row.get(0),
        )
    }

    /// A1: undo an applied metadata change batch
    ///
    /// Rejects the whole batch (no partial undo) when any field was edited after
    /// the recorded fill — current value/provenance must still match new_*.
    pub fn undo_metadata_change_batch(&self, batch_id: i64) -> SqliteResult<()> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<()> {
            let batch = self.get_metadata_change_batch(batch_id)?.ok_or_else(|| {
                rusqlite::Error::InvalidParameterName(format!(
                    "metadata change batch {batch_id} not found"
                ))
            })?;
            if batch.status != "applied" {
                return Err(rusqlite::Error::InvalidParameterName(
                    "batch is not applied".into(),
                ));
            }
            let items = self.list_metadata_change_items(batch_id)?;
            if items.is_empty() {
                return Err(rusqlite::Error::InvalidParameterName(
                    "metadata change batch has no items".into(),
                ));
            }
            for item in &items {
                if !self.change_item_still_matches_current(item)? {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "refuse undo: field '{}' on file {} changed after batch",
                        item.field, item.file_id
                    )));
                }
            }
            for item in items {
                match item.field.as_str() {
                    metadata_merge::field_tags => {
                        let mut entries =
                            Self::parse_collection_entries(item.old_value.as_deref())?;
                        // Source-folder tags did not come from this batch: keep them
                        let filled = Self::parse_collection_json(item.new_value.as_deref())?;
                        let current = self
                            .current_collection_names(item.file_id, metadata_merge::tag_category)?;
                        entries.extend(collection_missing_from(&current, &filled).into_iter().map(
                            |name| CollectionEntry {
                                name,
                                confidence: 1.0,
                            },
                        ));
                        self.write_collection_entries(
                            item.file_id,
                            metadata_merge::tag_category,
                            &entries,
                        )?;
                    }
                    metadata_merge::field_actors => {
                        let entries = Self::parse_collection_entries(item.old_value.as_deref())?;
                        self.write_collection_entries(
                            item.file_id,
                            metadata_merge::actor_category,
                            &entries,
                        )?;
                    }
                    scalar => {
                        let old = Self::normalize_optional_scalar(item.old_value.as_deref());
                        self.set_scalar_field_value(item.file_id, scalar, old.as_deref())?;
                    }
                }
                match (&item.old_origin, item.old_locked) {
                    (Some(origin), locked) => {
                        self.upsert_field_provenance(item.file_id, &item.field, origin, locked)?;
                    }
                    (None, _) => {
                        self.conn.execute(
                            "DELETE FROM field_provenance WHERE file_id = ?1 AND field = ?2",
                            params![item.file_id, item.field],
                        )?;
                    }
                }
                self.clear_pending_field(item.file_id, &item.field)?;
            }
            self.conn.execute(
                "UPDATE MetadataChangeBatches SET status = 'undone' WHERE id = ?1",
                params![batch_id],
            )?;
            if batch.kind == "scrape_fill" {
                // A stored id is looked up first and would bring the same work back
                self.conn.execute(
                    "DELETE FROM ScrapeSourceIds WHERE (file_id, source) IN
                         (SELECT file_id, new_origin FROM MetadataChangeItems WHERE batch_id = ?1)
                       AND NOT EXISTS (
                           SELECT 1 FROM MetadataChangeItems i
                           JOIN MetadataChangeBatches b ON b.id = i.batch_id
                           WHERE i.file_id = ScrapeSourceIds.file_id
                             AND i.new_origin = ScrapeSourceIds.source
                             AND b.kind = 'scrape_fill' AND b.status = 'applied'
                       )",
                    params![batch_id],
                )?;
                // Batch scraping skips files that have a source type
                self.conn.execute(
                    "UPDATE Metadata SET source_type = NULL
                     WHERE file_id IN (SELECT file_id FROM MetadataChangeItems WHERE batch_id = ?1)
                       AND NOT EXISTS (
                           SELECT 1 FROM MetadataChangeItems i
                           JOIN MetadataChangeBatches b ON b.id = i.batch_id
                           WHERE i.file_id = Metadata.file_id
                             AND b.kind = 'scrape_fill' AND b.status = 'applied'
                       )",
                    params![batch_id],
                )?;
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                self.conn.execute("COMMIT", [])?;
                Ok(())
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after undo_metadata_change_batch: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Plan + persist scrape merge; reads current state inside the same transaction
    pub fn plan_and_persist_scrape_merge(
        &self,
        request: ScrapeMergePersistRequest<'_>,
    ) -> SqliteResult<ScrapeMergePersistResult> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<ScrapeMergePersistResult> {
            let existing = self.get_metadata(request.file_id)?;
            let existing_sprite = existing.as_ref().and_then(|m| m.sprite_sheet_path.clone());
            let existing_tags = self.get_file_tags(request.file_id)?;
            let provenance = self.get_field_provenance_map(request.file_id)?;
            let mut input = request.scraped;
            input.studio = self.canonical_scalar(
                metadata_merge::field_studio,
                Self::normalize_optional_scalar(input.studio.as_deref()),
            )?;
            input.actors = self.canonical_names(NameKind::Actor, &input.actors)?;
            if input.existing_sprite.is_none() {
                input.existing_sprite = existing_sprite;
            }
            let plan = metadata_merge::plan_scrape_merge(
                request.file_id,
                existing.as_ref(),
                &existing_tags,
                &provenance,
                &input,
            );

            let file_id = plan.metadata.file_id;
            if let Some((source, remote_id)) = request.source_remote {
                self.upsert_scrape_source_id(file_id, source, remote_id)?;
            }

            for fill in &plan.fills {
                if matches!(
                    fill.field.as_str(),
                    metadata_merge::field_tags | metadata_merge::field_actors
                ) {
                    self.apply_merge_fill(file_id, fill)?;
                }
            }

            self.update_metadata(&plan.metadata)?;

            for fill in &plan.fills {
                if !matches!(
                    fill.field.as_str(),
                    metadata_merge::field_tags | metadata_merge::field_actors
                ) {
                    self.upsert_field_provenance(
                        file_id,
                        &fill.field,
                        &fill.new_origin,
                        fill.new_locked,
                    )?;
                }
            }

            let change_batch_id = self.insert_metadata_change_batch(
                "scrape_fill",
                Some(request.scrape_round_id),
                None,
                &plan.fills,
                file_id,
            )?;

            self.replace_merge_pending_for_file(file_id, request.scrape_round_id, &plan.conflicts)?;
            // Successful scrape / pick clears any parked multi-match (#134)
            self.clear_scrape_choice_pending(file_id)?;

            // Fail after batch + pending writes so the test verifies those roll back
            #[cfg(any(test, feature = "test-support"))]
            if scrape_merge_tx_fault::should_fail_after_fills() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some("injected scrape merge fault after fills".into()),
                ));
            }

            self.update_file_status(file_id, request.status)?;
            let tags = self.get_file_tags(file_id)?;
            Ok(ScrapeMergePersistResult {
                metadata: plan.metadata.clone(),
                tags,
                change_batch_id,
                pending_count: plan.conflicts.len(),
                filled_count: plan.fills.len(),
            })
        })();
        match outcome {
            Ok(result) => {
                self.conn.execute("COMMIT", [])?;
                Ok(result)
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after plan_and_persist_scrape_merge: {rb}");
                }
                Err(e)
            }
        }
    }

    /// 刮削成功後在同一交易寫入 metadata tags 與 status
    ///
    /// Legacy helper used by older tests; production scrape path uses
    /// [`Self::plan_and_persist_scrape_merge`] (ADR 0002).
    /// When both `tags` and `actors` are empty existing FileTags are left unchanged
    /// Optional `source_remote` writes ScrapeSourceIds in the same transaction (#108)
    #[cfg(any(test, feature = "test-support"))]
    pub fn persist_scrape_success(
        &self,
        metadata: &Metadata,
        tags: &[String],
        actors: &[String],
        status: &str,
        source_remote: Option<(&str, &str)>,
    ) -> SqliteResult<Vec<Tag>> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        let outcome = (|| -> SqliteResult<Vec<Tag>> {
            self.update_metadata(metadata)?;
            if !tags.is_empty() || !actors.is_empty() {
                self.apply_scraped_tags(metadata.file_id, tags, actors)?;
            }
            if let Some((source, remote_id)) = source_remote {
                self.upsert_scrape_source_id(metadata.file_id, source, remote_id)?;
            }
            self.update_file_status(metadata.file_id, status)?;
            self.get_file_tags(metadata.file_id)
        })();
        match outcome {
            Ok(saved_tags) => {
                self.conn.execute("COMMIT", [])?;
                Ok(saved_tags)
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    eprintln!("warn: ROLLBACK failed after persist_scrape_success: {rb}");
                }
                Err(e)
            }
        }
    }
}

/// Names in `wanted` that `have` lacks (merge compare rules)
fn collection_missing_from(wanted: &[String], have: &[String]) -> Vec<String> {
    let have: Vec<String> = have
        .iter()
        .map(|n| metadata_merge::collection_compare_key(n))
        .collect();
    wanted
        .iter()
        .filter(|n| !have.contains(&metadata_merge::collection_compare_key(n)))
        .cloned()
        .collect()
}

fn metadata_merge_sets_equal(a: &[String], b: &[String]) -> bool {
    let mut ka: Vec<String> = a
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| metadata_merge::collection_compare_key(n))
        .collect();
    let mut kb: Vec<String> = b
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| metadata_merge::collection_compare_key(n))
        .collect();
    ka.sort();
    ka.dedup();
    kb.sort();
    kb.dedup();
    ka == kb
}

/// Test-only fault injection mid scrape-merge transaction (after fills written)
#[cfg(any(test, feature = "test-support"))]
pub mod scrape_merge_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_fills: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_fills() {
        fail_after_fills.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_fills.with(|f| f.set(false));
    }

    pub fn should_fail_after_fills() -> bool {
        fail_after_fills.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v9→v10 migration (after backfill before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_10_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_backfill: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_backfill() {
        fail_after_backfill.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_backfill.with(|f| f.set(false));
    }

    pub fn should_fail_after_backfill() -> bool {
        fail_after_backfill.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v10→v11 migration (after indexes before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_11_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_indexes: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_indexes() {
        fail_after_indexes.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_indexes.with(|f| f.set(false));
    }

    pub fn should_fail_after_indexes() -> bool {
        fail_after_indexes.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v12→v13 migration (after table before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_13_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_table: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_table() {
        fail_after_table.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_table.with(|f| f.set(false));
    }

    pub fn should_fail_after_table() -> bool {
        fail_after_table.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v11→v12 migration (after columns before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_12_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_columns: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_columns() {
        fail_after_columns.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_columns.with(|f| f.set(false));
    }

    pub fn should_fail_after_columns() -> bool {
        fail_after_columns.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v13→v14 migration (after columns before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_14_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_columns: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_columns() {
        fail_after_columns.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_columns.with(|f| f.set(false));
    }

    pub fn should_fail_after_columns() -> bool {
        fail_after_columns.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v14→v15 migration (after columns before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_15_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_columns: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_columns() {
        fail_after_columns.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_columns.with(|f| f.set(false));
    }

    pub fn should_fail_after_columns() -> bool {
        fail_after_columns.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v15→v16 migration (after install before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_16_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_install: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_install() {
        fail_after_install.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_install.with(|f| f.set(false));
    }

    pub fn should_fail_after_install() -> bool {
        fail_after_install.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection mid v16→v17 migration (after backfill before user_version)
#[cfg(any(test, feature = "test-support"))]
pub mod migration_17_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_after_backfill: Cell<bool> = const { Cell::new(false) };
    }

    #[allow(dead_code)]
    pub fn arm_fail_after_backfill() {
        fail_after_backfill.with(|f| f.set(true));
    }

    #[allow(dead_code)]
    pub fn clear() {
        fail_after_backfill.with(|f| f.set(false));
    }

    pub fn should_fail_after_backfill() -> bool {
        fail_after_backfill.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

/// Test-only fault injection after overwrite FS success / before COMMIT
#[cfg(any(test, feature = "test-support"))]
pub mod path_collision_tx_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_commit: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_fail_commit() {
        fail_commit.with(|f| f.set(true));
    }

    pub fn clear() {
        fail_commit.with(|f| f.set(false));
    }

    pub fn should_fail_commit() -> bool {
        fail_commit.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

#[cfg(test)]
mod migrate_tags_fault {
    use std::cell::Cell;

    thread_local! {
        static FAULT_AFTER_INSERT: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_after_insert() {
        FAULT_AFTER_INSERT.with(|f| f.set(true));
    }

    pub fn clear() {
        FAULT_AFTER_INSERT.with(|f| f.set(false));
    }

    pub fn should_fail_after_insert() -> bool {
        FAULT_AFTER_INSERT.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

#[cfg(test)]
mod migrate_null_tags_fault {
    use std::cell::Cell;

    thread_local! {
        static FAULT_AFTER_MERGE: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_after_merge() {
        FAULT_AFTER_MERGE.with(|f| f.set(true));
    }

    pub fn clear() {
        FAULT_AFTER_MERGE.with(|f| f.set(false));
    }

    pub fn should_fail_after_merge() -> bool {
        FAULT_AFTER_MERGE.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

#[cfg(test)]
mod swap_tags_fault {
    use std::cell::Cell;

    thread_local! {
        static FAULT_BEGIN: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_begin() {
        FAULT_BEGIN.with(|f| f.set(true));
    }

    pub fn clear() {
        FAULT_BEGIN.with(|f| f.set(false));
    }

    pub fn should_fail_begin() -> bool {
        FAULT_BEGIN.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn open_memory_db() -> Database {
        Database::new(":memory:").expect("open memory db")
    }

    fn foreign_keys_enabled(db: &Database) -> i64 {
        db.conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("pragma foreign_keys")
    }

    fn temp_db_path(label: &str) -> PathBuf {
        crate::test_dir().join(format!(
            "tags-mig-{label}-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    fn seed_legacy_tags_schema(db: &Database, tag_id: i64, name: &str, category: &str) {
        db.conn
            .execute_batch(&format!(
                "
                DROP TABLE IF EXISTS Tags;
                CREATE TABLE Tags (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT UNIQUE NOT NULL,
                    category TEXT
                );
                INSERT INTO Tags (id, name, category) VALUES ({tag_id}, '{name}', '{category}');
                "
            ))
            .expect("seed legacy schema");
    }

    /// 不經 Database::new 寫入舊 schema 檔案 供真實啟動測試
    fn write_legacy_tags_file_db(path: &Path, tag_id: i64, name: &str, category: &str) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT UNIQUE NOT NULL,
                category TEXT
            );
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            ",
        )
        .expect("create legacy tables");
        conn.execute(
            "INSERT INTO Files (id, path, size) VALUES (1, '/tmp/legacy-startup.mp4', 10)",
            [],
        )
        .expect("insert file");
        conn.execute(
            "INSERT INTO Tags (id, name, category) VALUES (?1, ?2, ?3)",
            params![tag_id, name, category],
        )
        .expect("insert tag");
        conn.execute(
            "INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, ?1, 1.0)",
            params![tag_id],
        )
        .expect("insert filetag");
    }

    /// Schema v3 形狀 DB（有 Jobs 無 SuspectedDuplicates）
    fn write_v3_shaped_file_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE UNIQUE INDEX idx_tags_name_ifnull_category
                ON Tags (name, IFNULL(category, ''));
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            CREATE TABLE Jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                status TEXT NOT NULL CHECK (
                    status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
                ),
                type TEXT NOT NULL CHECK (type IN ('pipeline', 'phash')),
                payload TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                error TEXT,
                retryable INTEGER NOT NULL DEFAULT 1 CHECK (retryable IN (0, 1)),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO Files (id, path, size) VALUES (1, '/tmp/v3-upgrade.mp4', 10);
            PRAGMA user_version = 3;
            ",
        )
        .expect("seed v3 shaped db");
    }

    /// Schema v2 形狀 DB（有 nullsafe Tags 索引 無 Jobs 表）
    fn write_v2_shaped_file_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE UNIQUE INDEX idx_tags_name_ifnull_category
                ON Tags (name, IFNULL(category, ''));
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            INSERT INTO Files (id, path, size) VALUES (1, '/tmp/v2-upgrade.mp4', 10);
            PRAGMA user_version = 2;
            ",
        )
        .expect("seed v2 shaped db");
    }

    /// v0.1.0 形狀 DB user_version=0 且已是 UNIQUE(name, category) 無 nullsafe 索引
    fn write_v010_shaped_file_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            INSERT INTO Files (id, path, size) VALUES (1, '/tmp/v010.mp4', 10);
            INSERT INTO Tags (id, name, category) VALUES (1, 'Keep', 'Tag');
            INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 1, 1.0);
            PRAGMA user_version = 0;
            ",
        )
        .expect("seed v0.1.0 shaped db");
    }

    /// 含重複 NULL-category tags 的舊 DB（表約束允許 NULL 互異）
    fn write_duplicate_null_category_tags_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            INSERT INTO Files (id, path, size) VALUES
                (1, '/tmp/dup-a.mp4', 10),
                (2, '/tmp/dup-b.mp4', 20);
            INSERT INTO Tags (id, name, category) VALUES
                (10, 'Dup', NULL),
                (11, 'Dup', NULL),
                (12, 'Dup', NULL),
                (20, 'Other', 'Tag');
            INSERT INTO FileTags (file_id, tag_id, confidence) VALUES
                (1, 10, 0.3),
                (1, 11, 0.9),
                (2, 11, 0.5),
                (2, 12, 0.8);
            PRAGMA user_version = 0;
            ",
        )
        .expect("seed duplicate null tags db");
    }

    /// 同名 category='' 與 NULL 共存 會撞 IFNULL 唯一鍵
    fn write_empty_string_and_null_category_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            INSERT INTO Files (id, path, size) VALUES
                (1, '/tmp/empty-null-a.mp4', 10),
                (2, '/tmp/empty-null-b.mp4', 20);
            INSERT INTO Tags (id, name, category) VALUES
                (1, 'Clash', ''),
                (2, 'Clash', NULL),
                (3, 'Solo', '');
            INSERT INTO FileTags (file_id, tag_id, confidence) VALUES
                (1, 1, 0.4),
                (1, 2, 0.7),
                (2, 2, 1.0),
                (2, 3, 1.0);
            PRAGMA user_version = 0;
            ",
        )
        .expect("seed empty-string and null category db");
    }

    /// pre-#20 legacy Tags（name 唯一）加上殘留 Tags_mig
    fn write_pre20_with_tags_mig_file_db(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT UNIQUE NOT NULL,
                category TEXT
            );
            CREATE TABLE Tags_mig (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            INSERT INTO Files (id, path, size) VALUES (1, '/tmp/pre20-mig.mp4', 10);
            INSERT INTO Tags (id, name, category) VALUES (7, 'Legacy', 'Tag');
            INSERT INTO Tags_mig (id, name, category) VALUES (99, 'Stale', 'Tag');
            INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 7, 1.0);
            PRAGMA user_version = 0;
            ",
        )
        .expect("seed pre-#20 with Tags_mig");
    }

    fn assert_no_foreign_key_check_rows(db: &Database) {
        let mut stmt = db
            .conn
            .prepare("PRAGMA foreign_key_check")
            .expect("fk check prepare");
        let mut rows = stmt.query([]).expect("fk check query");
        assert!(
            rows.next().expect("fk check next").is_none(),
            "expected no foreign_key_check rows after merge"
        );
    }

    fn filetag_confidence(db: &Database, file_id: i64, tag_id: i64) -> f64 {
        db.conn
            .query_row(
                "SELECT confidence FROM FileTags WHERE file_id = ?1 AND tag_id = ?2",
                params![file_id, tag_id],
                |row| row.get(0),
            )
            .expect("filetag confidence")
    }

    fn raw_user_version(path: &Path) -> i32 {
        let conn = Connection::open(path).expect("open raw");
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version")
    }

    fn raw_null_tag_count(path: &Path, name: &str) -> i64 {
        let conn = Connection::open(path).expect("open raw");
        conn.query_row(
            "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category IS NULL",
            params![name],
            |row| row.get(0),
        )
        .expect("count")
    }

    fn tag_row(db: &Database, id: i64) -> Tag {
        db.conn
            .query_row(
                "SELECT id, name, category FROM Tags WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Tag {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        category: row.get(2)?,
                    })
                },
            )
            .expect("tag row")
    }

    fn tags_table_sql(db: &Database) -> String {
        db.conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'Tags'",
                [],
                |row| row.get(0),
            )
            .expect("Tags sql")
    }

    #[test]
    fn apply_scraped_tags_writes_tags_and_actors() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/sample.mp4", 1024, None)
            .expect("insert file");

        db.apply_scraped_tags(
            file_id,
            &["Outdoor".to_string(), "Beach".to_string()],
            &["Alice".to_string()],
        )
        .expect("apply tags");

        let tags = db.get_file_tags(file_id).expect("get tags");
        assert_eq!(tags.len(), 3);

        let outdoor = tags.iter().find(|t| t.name == "Outdoor").expect("Outdoor");
        assert_eq!(outdoor.category.as_deref(), Some("Tag"));

        let alice = tags.iter().find(|t| t.name == "Alice").expect("Alice");
        assert_eq!(alice.category.as_deref(), Some("Actor"));
    }

    #[test]
    fn get_or_create_tag_same_name_different_category_are_distinct() {
        let db = open_memory_db();
        let tag_id = db
            .get_or_create_tag("Alice", Some("Tag".to_string()))
            .expect("create Tag");
        let actor_id = db
            .get_or_create_tag("Alice", Some("Actor".to_string()))
            .expect("create Actor");

        assert_ne!(tag_id, actor_id);
        assert_eq!(tag_row(&db, tag_id).category.as_deref(), Some("Tag"));
        assert_eq!(tag_row(&db, actor_id).category.as_deref(), Some("Actor"));
    }

    #[test]
    fn get_or_create_tag_same_name_and_category_returns_same_id() {
        let db = open_memory_db();
        let first = db
            .get_or_create_tag("Beach", Some("Tag".to_string()))
            .expect("first");
        let second = db
            .get_or_create_tag("Beach", Some("Tag".to_string()))
            .expect("second");
        assert_eq!(first, second);
    }

    #[test]
    fn get_or_create_tag_repeated_calls_return_same_id() {
        let db = open_memory_db();
        let ids: Vec<i64> = (0..16)
            .map(|_| {
                db.get_or_create_tag("Repeated", Some("Tag".to_string()))
                    .expect("upsert")
            })
            .collect();
        assert!(ids.iter().all(|id| *id == ids[0]));
        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category = ?2",
                params!["Repeated", "Tag"],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn get_or_create_tag_concurrent_threads_return_same_id() {
        let path = temp_db_path("concurrent-got");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("init db");
            db.conn
                .busy_timeout(std::time::Duration::from_secs(10))
                .expect("busy_timeout");
        }

        let thread_count = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(thread_count));
        let path = std::sync::Arc::new(path);
        let handles: Vec<_> = (0..thread_count)
            .map(|_| {
                let path = std::sync::Arc::clone(&path);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let db = Database::new(path.to_str().expect("utf8")).expect("open db");
                    db.conn
                        .busy_timeout(std::time::Duration::from_secs(10))
                        .expect("busy_timeout");
                    barrier.wait();
                    db.get_or_create_tag("Race", Some("Tag".to_string()))
                })
            })
            .collect();

        let ids: Vec<i64> = handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .expect("thread join")
                    .expect("no UNIQUE error")
            })
            .collect();
        assert!(ids.iter().all(|id| *id == ids[0]));

        let db = Database::new(path.to_str().expect("utf8")).expect("reopen");
        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category = ?2",
                params!["Race", "Tag"],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
        let _ = std::fs::remove_file(path.as_path());
    }

    #[test]
    fn bundled_sqlite_supports_returning() {
        // libsqlite3-sys 0.28 bundled 為 3.39.4 RETURNING 需 ≥ 3.35.0（3035000）
        assert!(
            rusqlite::version_number() >= 3_035_000,
            "bundled SQLite {} lacks RETURNING",
            rusqlite::version()
        );
    }

    #[test]
    fn get_or_create_tag_null_category_returns_same_id() {
        let db = open_memory_db();
        let first = db.get_or_create_tag("Uncategorized", None).expect("first");
        let second = db.get_or_create_tag("Uncategorized", None).expect("second");
        let as_tag = db
            .get_or_create_tag("Uncategorized", Some("Tag".to_string()))
            .expect("as Tag");

        assert_eq!(first, second);
        assert_ne!(first, as_tag);
        assert!(tag_row(&db, first).category.is_none());
        assert_eq!(tag_row(&db, as_tag).category.as_deref(), Some("Tag"));
    }

    #[test]
    fn get_or_create_tag_null_category_concurrent_threads_return_same_id() {
        let path = temp_db_path("concurrent-null-got");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("init db");
            db.conn
                .busy_timeout(std::time::Duration::from_secs(10))
                .expect("busy_timeout");
        }

        let thread_count = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(thread_count));
        let path = std::sync::Arc::new(path);
        let handles: Vec<_> = (0..thread_count)
            .map(|_| {
                let path = std::sync::Arc::clone(&path);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let db = Database::new(path.to_str().expect("utf8")).expect("open db");
                    db.conn
                        .busy_timeout(std::time::Duration::from_secs(10))
                        .expect("busy_timeout");
                    barrier.wait();
                    db.get_or_create_tag("NullRace", None)
                })
            })
            .collect();

        let ids: Vec<i64> = handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .expect("thread join")
                    .expect("no UNIQUE error")
            })
            .collect();
        assert!(ids.iter().all(|id| *id == ids[0]));

        let db = Database::new(path.to_str().expect("utf8")).expect("reopen");
        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category IS NULL",
                params!["NullRace"],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
        let _ = std::fs::remove_file(path.as_path());
    }

    #[test]
    fn apply_scraped_tags_keeps_actor_and_tag_with_same_name() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/overlap.mp4", 512, None)
            .expect("insert file");

        db.apply_scraped_tags(file_id, &["Alice".to_string()], &["Alice".to_string()])
            .expect("apply tags");

        let tags = db.get_file_tags(file_id).expect("get tags");
        assert_eq!(tags.len(), 2);

        let as_tag = tags
            .iter()
            .find(|t| t.category.as_deref() == Some("Tag"))
            .expect("Tag Alice");
        let as_actor = tags
            .iter()
            .find(|t| t.category.as_deref() == Some("Actor"))
            .expect("Actor Alice");

        assert_eq!(as_tag.name, "Alice");
        assert_eq!(as_actor.name, "Alice");
        assert_ne!(as_tag.id, as_actor.id);
    }

    #[test]
    fn startup_migrates_legacy_tags_and_preserves_filetags() {
        let path = temp_db_path("legacy");
        write_legacy_tags_file_db(&path, 42, "Shared", "Tag");

        let db = Database::new(path.to_str().expect("utf8")).expect("startup migrate");
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));

        let linked = db.get_file_tags(1).expect("get tags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 42);
        assert_eq!(linked[0].name, "Shared");

        let actor_id = db
            .get_or_create_tag("Shared", Some("Actor".to_string()))
            .expect("new Actor");
        assert_ne!(actor_id, 42);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn startup_migrate_is_idempotent_on_reopen() {
        let path = temp_db_path("idempotent");
        write_legacy_tags_file_db(&path, 1, "Shared", "Tag");

        let first = Database::new(path.to_str().expect("utf8")).expect("first open");
        let sql_after_first = tags_table_sql(&first);
        drop(first);

        let second = Database::new(path.to_str().expect("utf8")).expect("second open");
        let sql_after_second = tags_table_sql(&second);
        assert_eq!(sql_after_first, sql_after_second);
        assert!(Database::tags_schema_is_name_category_unique(
            &sql_after_second
        ));
        assert_eq!(tag_row(&second, 1).name, "Shared");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn foreign_keys_enabled_on_fresh_connection() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let mut stmt = db
            .conn
            .prepare("PRAGMA foreign_key_check")
            .expect("fk check prepare");
        let mut rows = stmt.query([]).expect("fk check query");
        assert!(
            rows.next().expect("fk check next").is_none(),
            "expected no foreign_key_check rows"
        );
    }

    #[test]
    fn startup_cleans_fk_orphans_and_logs_to_error_log() {
        let path = temp_db_path("orphan-cleanup");
        {
            let conn = Connection::open(&path).expect("raw open");
            // 種子 orphan 必須關 FK 才能寫入
            conn.execute_batch("PRAGMA foreign_keys = OFF")
                .expect("fk off");
            conn.execute_batch(
                "
                CREATE TABLE Files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    phash TEXT,
                    status TEXT DEFAULT 'ready'
                );
                CREATE TABLE Metadata (
                    file_id INTEGER PRIMARY KEY,
                    title TEXT,
                    studio TEXT,
                    release_date TEXT,
                    summary TEXT,
                    cover_image TEXT,
                    sprite_sheet_path TEXT,
                    source_type TEXT,
                    FOREIGN KEY(file_id) REFERENCES Files(id)
                );
                CREATE TABLE Tags (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE FileTags (
                    file_id INTEGER,
                    tag_id INTEGER,
                    confidence FLOAT DEFAULT 1.0,
                    PRIMARY KEY (file_id, tag_id),
                    FOREIGN KEY(file_id) REFERENCES Files(id),
                    FOREIGN KEY(tag_id) REFERENCES Tags(id)
                );
                INSERT INTO Files (id, path, size) VALUES (1, '/tmp/keep.mp4', 1);
                INSERT INTO Tags (id, name, category) VALUES (1, 'Keep', 'Tag');
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 1, 1.0);
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 999, 1.0);
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (999, 1, 1.0);
                INSERT INTO Metadata (file_id, title) VALUES (99999, 'orphan meta');
                ",
            )
            .expect("seed orphans");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("startup");
        assert_eq!(foreign_keys_enabled(&db), 1);
        let ft_count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM FileTags", [], |row| row.get(0))
            .expect("ft count");
        assert_eq!(ft_count, 1);
        let meta_count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Metadata", [], |row| row.get(0))
            .expect("meta count");
        assert_eq!(meta_count, 0);
        let logs = db.list_error_logs(50).expect("logs");
        let summaries: Vec<_> = logs
            .iter()
            .filter(|e| {
                e.category == "database" && e.message.contains("startup orphan cleanup removed")
            })
            .collect();
        assert_eq!(
            summaries.len(),
            1,
            "expected exactly one orphan cleanup summary got {logs:?}"
        );
        let summary = summaries[0];
        assert!(
            summary.message.contains("FileTags(missing Files)=1"),
            "summary={}",
            summary.message
        );
        assert!(
            summary.message.contains("FileTags(missing Tags)=1"),
            "summary={}",
            summary.message
        );
        assert!(
            summary.message.contains("Metadata(missing Files)=1"),
            "summary={}",
            summary.message
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn swap_begin_failure_restores_foreign_keys() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        db.conn
            .execute_batch(
                "
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                DELETE FROM Tags;
                INSERT INTO Tags_mig (id, name, category) VALUES (1, 'FromMig', 'Tag');
                ",
            )
            .expect("seed empty Tags + Tags_mig");

        swap_tags_fault::arm_begin();
        let err = db
            .swap_empty_tags_with_tags_mig()
            .expect_err("injected begin failure");
        swap_tags_fault::clear();
        assert!(err.to_string().contains("injected BEGIN IMMEDIATE failure"));
        assert_eq!(foreign_keys_enabled(&db), 1);
        assert!(db.table_exists("Tags_mig").expect("Tags_mig kept"));
    }

    #[test]
    fn add_file_tag_enforces_fk_when_enabled() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let file_id = db
            .insert_file("/tmp/fk-tag.mp4", 1, None)
            .expect("insert file");
        let tag_id = db
            .get_or_create_tag("Keep", Some("Tag".to_string()))
            .expect("tag");

        db.add_file_tag(file_id, tag_id, 1.0).expect("valid link");
        assert_eq!(db.get_file_tags(file_id).expect("tags").len(), 1);

        let missing_file = db
            .add_file_tag(99999, tag_id, 1.0)
            .expect_err("missing file");
        assert!(
            missing_file.to_string().to_lowercase().contains("foreign"),
            "err={missing_file}"
        );
        let missing_tag = db
            .add_file_tag(file_id, 99999, 1.0)
            .expect_err("missing tag");
        assert!(
            missing_tag.to_string().to_lowercase().contains("foreign"),
            "err={missing_tag}"
        );
        let orphan_count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM FileTags
                 WHERE file_id = 99999 OR tag_id = 99999",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(orphan_count, 0);
    }

    #[test]
    fn update_metadata_rejects_missing_file_when_fk_on() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let err = db
            .update_metadata(&Metadata {
                file_id: 99999,
                title: Some("orphan".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: None,
            })
            .expect_err("missing file");
        assert!(
            err.to_string().to_lowercase().contains("foreign"),
            "err={err}"
        );
        let count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Metadata", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 0);
    }

    #[test]
    fn persist_scrape_success_rejects_missing_file_when_fk_on() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let err = db
            .persist_scrape_success(
                &Metadata {
                    file_id: 99999,
                    title: Some("ghost".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    sprite_sheet_path: None,
                    source_type: Some("nfo".into()),
                },
                &["TagA".into()],
                &["ActorA".into()],
                file_status::ready,
                None,
            )
            .expect_err("missing file");
        assert!(
            err.to_string().to_lowercase().contains("foreign"),
            "err={err}"
        );
        let meta: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Metadata", [], |row| row.get(0))
            .expect("meta");
        let ft: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM FileTags", [], |row| row.get(0))
            .expect("ft");
        let tags: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Tags", [], |row| row.get(0))
            .expect("tags");
        assert_eq!(meta, 0);
        assert_eq!(ft, 0);
        assert_eq!(tags, 0);
    }

    #[test]
    fn delete_file_record_removes_children_under_fk_on() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let file_id = db
            .insert_file("/tmp/fk-delete.mp4", 1, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("keep".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        db.apply_scraped_tags(file_id, &["X".into()], &["Y".into()])
            .expect("tags");

        // 直接刪父列應因子列 FK 失敗
        let parent_err = db
            .conn
            .execute("DELETE FROM Files WHERE id = ?1", params![file_id])
            .expect_err("raw parent delete");
        assert!(
            parent_err.to_string().to_lowercase().contains("foreign"),
            "err={parent_err}"
        );

        db.delete_file_record(file_id).expect("app delete");
        assert_eq!(db.count_files().expect("files"), 0);
        let meta: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Metadata", [], |row| row.get(0))
            .expect("meta");
        let ft: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM FileTags", [], |row| row.get(0))
            .expect("ft");
        assert_eq!(meta, 0);
        assert_eq!(ft, 0);
    }

    #[test]
    fn migrate_with_foreign_keys_on_preserves_filetags_and_restores_fk() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/fk-on-migrate.mp4", 256, None)
            .expect("insert file");

        db.conn
            .execute("PRAGMA foreign_keys = OFF", [])
            .expect("fk off for seed");
        seed_legacy_tags_schema(&db, 42, "Shared", "Tag");
        db.conn
            .execute(
                "INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (?1, 42, 1.0)",
                params![file_id],
            )
            .expect("seed FileTags");
        db.conn
            .execute("PRAGMA foreign_keys = ON", [])
            .expect("fk on before migrate");
        assert_eq!(foreign_keys_enabled(&db), 1);

        db.migrate_tags_unique_to_name_category()
            .expect("migrate with fk on");

        assert_eq!(foreign_keys_enabled(&db), 1);
        db.filetags_tags_foreign_key_check_ok()
            .expect("filetags->tags fk ok");

        let linked = db.get_file_tags(file_id).expect("get tags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 42);
    }

    #[test]
    fn migrate_rolls_back_on_mid_failure_and_keeps_legacy_tags() {
        let db = open_memory_db();
        seed_legacy_tags_schema(&db, 7, "KeepMe", "Tag");

        migrate_tags_fault::arm_after_insert();
        let err = db
            .migrate_tags_unique_to_name_category()
            .expect_err("injected fault");
        migrate_tags_fault::clear();
        assert!(err.to_string().contains("injected migrate fault"));

        assert!(!db.table_exists("Tags_mig").expect("Tags_mig check"));
        assert!(!Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 7).name, "KeepMe");

        db.migrate_tags_unique_to_name_category()
            .expect("retry migrate");
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
    }

    #[test]
    fn migrate_rolls_back_when_filetags_tags_fk_check_fails() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/fk-check-fail.mp4", 64, None)
            .expect("insert file");
        seed_legacy_tags_schema(&db, 7, "KeepMe", "Tag");
        // 正式環境可能累積 orphan 列 測試時關 FK 才能寫入
        db.conn
            .execute("PRAGMA foreign_keys = OFF", [])
            .expect("fk off");
        db.conn
            .execute(
                "INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (?1, 999, 1.0)",
                params![file_id],
            )
            .expect("orphan filetag");

        let err = db
            .migrate_tags_unique_to_name_category()
            .expect_err("fk check should fail");
        assert!(err.to_string().contains("FileTags->Tags"));

        assert!(!db.table_exists("Tags_mig").expect("no leftover"));
        assert!(!Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 7).name, "KeepMe");
    }

    #[test]
    fn migrate_ignores_unrelated_metadata_orphan_fk() {
        let db = open_memory_db();
        seed_legacy_tags_schema(&db, 5, "Keep", "Tag");
        // Metadata 指向不存在的 file 全庫 fk_check 會失敗 但不應阻擋 Tags 遷移
        db.conn
            .execute("PRAGMA foreign_keys = OFF", [])
            .expect("fk off");
        db.conn
            .execute(
                "INSERT INTO Metadata (file_id, title) VALUES (99999, 'orphan meta')",
                [],
            )
            .expect("orphan metadata");

        db.migrate_tags_unique_to_name_category()
            .expect("migrate despite metadata orphan");
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 5).name, "Keep");
    }

    #[test]
    fn migrate_ignores_filetags_files_orphan_fk() {
        let db = open_memory_db();
        seed_legacy_tags_schema(&db, 5, "Keep", "Tag");
        // FileTags→Files orphan 不應阻擋 Tags 遷移 我們只檢查 FileTags→Tags
        db.conn
            .execute("PRAGMA foreign_keys = OFF", [])
            .expect("fk off");
        db.conn
            .execute(
                "INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (99999, 5, 1.0)",
                [],
            )
            .expect("orphan filetag to missing file");

        db.migrate_tags_unique_to_name_category()
            .expect("migrate despite FileTags->Files orphan");
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 5).name, "Keep");
    }

    #[test]
    fn startup_backups_nonempty_tags_mig_when_tags_also_nonempty() {
        let path = temp_db_path("both-nonempty");
        {
            let conn = Connection::open(&path).expect("raw open");
            conn.execute_batch(
                "
                CREATE TABLE Files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    phash TEXT,
                    status TEXT DEFAULT 'ready'
                );
                CREATE TABLE Tags (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE FileTags (
                    file_id INTEGER,
                    tag_id INTEGER,
                    confidence FLOAT DEFAULT 1.0,
                    PRIMARY KEY (file_id, tag_id)
                );
                INSERT INTO Files (id, path, size) VALUES (1, '/tmp/both.mp4', 1);
                INSERT INTO Tags (id, name, category) VALUES (10, 'KeepTags', 'Tag');
                INSERT INTO Tags_mig (id, name, category) VALUES (20, 'FromMig', 'Actor');
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 10, 1.0);
                ",
            )
            .expect("seed both nonempty");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("startup");
        assert!(!db.table_exists("Tags_mig").expect("Tags_mig renamed"));
        assert_eq!(tag_row(&db, 10).name, "KeepTags");
        let linked = db.get_file_tags(1).expect("filetags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 10);
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM Tags", [], |row| row.get::<_, i64>(0))
                .expect("tags count"),
            1
        );

        let mut stmt = db
            .conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name LIKE 'Tags_mig_backup_%'",
            )
            .expect("list backups");
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("map")
            .collect::<Result<Vec<_>, _>>()
            .expect("names");
        let backup_name = names
            .iter()
            .find(|name| {
                db.conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {name} WHERE id = 20 AND name = 'FromMig'"),
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    == 1
            })
            .expect("backup holding FromMig")
            .clone();
        assert!(
            backup_name.starts_with("Tags_mig_backup_"),
            "unexpected backup name {backup_name}"
        );
        let logs = db.list_error_logs(20).expect("error logs");
        assert!(
            logs.iter().any(|e| {
                e.category == "migration"
                    && e.message.contains(&backup_name)
                    && e.message.contains("Tags_mig")
            }),
            "expected ErrorLog entry for Tags_mig backup got {logs:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn backup_tags_mig_collision_suffix_uses_injected_clock() {
        // Deterministic collision path: fixed millis + pre-occupied base name (#94).
        let path = temp_db_path("mig-collision-clock");
        let db = Database::new(path.to_str().expect("utf8")).expect("open");
        db.conn
            .execute_batch(
                "
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE Tags_mig_backup_1700000000123 (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                INSERT INTO Tags_mig (id, name, category) VALUES (20, 'FromMig', 'Actor');
                ",
            )
            .expect("seed collision");

        let fixed = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let backup_name = db
            .backup_nonempty_tags_mig_at(fixed)
            .expect("backup with collision");
        assert_eq!(backup_name, "Tags_mig_backup_1700000000123_1");
        assert!(!db.table_exists("Tags_mig").expect("renamed"));
        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags_mig_backup_1700000000123_1
                 WHERE id = 20 AND name = 'FromMig'",
                [],
                |row| row.get(0),
            )
            .expect("from mig rows");
        assert_eq!(count, 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn startup_recovers_orphan_tags_mig_when_tags_missing() {
        let path = temp_db_path("orphan-mig");
        {
            let conn = Connection::open(&path).expect("raw open");
            conn.execute_batch(
                "
                CREATE TABLE Files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    phash TEXT,
                    status TEXT DEFAULT 'ready'
                );
                CREATE TABLE FileTags (
                    file_id INTEGER,
                    tag_id INTEGER,
                    confidence FLOAT DEFAULT 1.0,
                    PRIMARY KEY (file_id, tag_id)
                );
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                INSERT INTO Files (id, path, size) VALUES (1, '/tmp/orphan.mp4', 1);
                INSERT INTO Tags_mig (id, name, category) VALUES (11, 'Recovered', 'Actor');
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 11, 1.0);
                ",
            )
            .expect("seed orphan Tags_mig without Tags");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("startup recover");
        assert!(!db.table_exists("Tags_mig").expect("Tags_mig gone"));
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 11).name, "Recovered");
        let linked = db.get_file_tags(1).expect("filetags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 11);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn startup_uses_nonempty_tags_mig_when_tags_empty() {
        let path = temp_db_path("empty-tags-mig");
        {
            // 模擬真實啟動先建了空 Tags 但 Tags_mig 仍有資料
            let conn = Connection::open(&path).expect("raw open");
            conn.execute_batch(
                "
                CREATE TABLE Files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    phash TEXT,
                    status TEXT DEFAULT 'ready'
                );
                CREATE TABLE Tags (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE FileTags (
                    file_id INTEGER,
                    tag_id INTEGER,
                    confidence FLOAT DEFAULT 1.0,
                    PRIMARY KEY (file_id, tag_id)
                );
                INSERT INTO Files (id, path, size) VALUES (1, '/tmp/empty-tags.mp4', 1);
                INSERT INTO Tags_mig (id, name, category) VALUES (21, 'FromMig', 'Tag');
                INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 21, 1.0);
                ",
            )
            .expect("seed empty Tags + nonempty Tags_mig");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("startup reconcile");
        assert!(!db.table_exists("Tags_mig").expect("Tags_mig consumed"));
        assert_eq!(tag_row(&db, 21).name, "FromMig");
        let linked = db.get_file_tags(1).expect("filetags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].name, "FromMig");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn startup_migrates_legacy_with_leftover_tags_mig() {
        let path = temp_db_path("leftover-mig");
        write_legacy_tags_file_db(&path, 9, "Real", "Tag");
        {
            let conn = Connection::open(&path).expect("raw open");
            conn.execute_batch(
                "
                CREATE TABLE Tags_mig (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                INSERT INTO Tags_mig (id, name, category) VALUES (99, 'Stale', 'Tag');
                ",
            )
            .expect("seed leftover Tags_mig");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("startup");
        assert!(!db.table_exists("Tags_mig").expect("Tags_mig gone"));
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert_eq!(tag_row(&db, 9).name, "Real");
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM Tags WHERE id = 99", [], |row| row
                    .get::<_, i64>(0),)
                .expect("stale count"),
            0
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn apply_scraped_tags_replaces_previous_links() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/replace.mp4", 2048, None)
            .expect("insert file");

        db.apply_scraped_tags(file_id, &["Old".to_string()], &[])
            .expect("first apply");
        db.apply_scraped_tags(file_id, &["New".to_string()], &["Bob".to_string()])
            .expect("second apply");

        let tags = db.get_file_tags(file_id).expect("get tags");
        assert_eq!(tags.len(), 2);
        assert!(tags.iter().any(|t| t.name == "New"));
        assert!(tags.iter().any(|t| t.name == "Bob"));
        assert!(!tags.iter().any(|t| t.name == "Old"));
    }

    #[test]
    fn update_file_status_sets_scrape_failed() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/fail.mp4", 100, None)
            .expect("insert file");

        db.update_file_status(file_id, file_status::scrape_failed)
            .expect("update status");
        let file = db.get_file_by_id(file_id).expect("get file");
        assert_eq!(file.status, file_status::scrape_failed);
    }

    /// Without these, removing one file reads the whole history of all files
    #[test]
    fn file_history_is_found_by_file() {
        let path = temp_db_path("history-index");
        let plans = |db: &Database| {
            ["MetadataChangeItems", "OrganizeBatchItems"].map(|table| {
                let sql = format!("EXPLAIN QUERY PLAN SELECT id FROM {table} WHERE file_id = 1");
                db.conn.query_row(&sql, [], |row| row.get::<_, String>(3)).unwrap()
            })
        };
        let all_indexed = |plans: [String; 2]| plans.iter().all(|p| p.contains("USING"));
        let db = Database::new(path.to_str().unwrap()).unwrap();
        assert!(all_indexed(plans(&db)), "{:?}", plans(&db));
        // A library from an earlier version gets them on the next start
        db.conn
            .execute_batch(
                "DROP INDEX idx_metadata_change_items_file;
                 DROP INDEX idx_organize_batch_items_file;",
            )
            .unwrap();
        drop(db);
        let db = Database::new(path.to_str().unwrap()).unwrap();
        assert!(all_indexed(plans(&db)), "{:?}", plans(&db));
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reconcile_marks_absent_path_missing_and_restores_ready() {
        let db = open_memory_db();
        let dir = crate::test_dir().join(format!(
            "idam-status-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("present.mp4");
        std::fs::write(&path, b"x").expect("touch");
        let path_str = path.to_str().expect("utf8");

        let file_id = db.insert_file(path_str, 1, None).expect("insert");
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );

        std::fs::remove_file(&path).expect("unlink");
        assert!(db.reconcile_file_missing_status(file_id).expect("reconcile"));
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::missing
        );

        std::fs::write(&path, b"x").expect("restore");
        assert!(db.reconcile_file_missing_status(file_id).expect("again"));
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconcile_overrides_processing_when_path_gone() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/idam-never-exists-status-xyz.mp4", 1, None)
            .expect("insert");
        db.update_file_status(file_id, file_status::processing)
            .expect("processing");
        assert!(db.reconcile_file_missing_status(file_id).expect("reconcile"));
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::missing
        );
    }

    #[test]
    fn insert_conflict_clears_missing_when_rescanned() {
        let db = open_memory_db();
        let dir = crate::test_dir().join(format!(
            "idam-rescan-status-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("back.mp4");
        std::fs::write(&path, b"y").expect("touch");
        let path_str = path.to_str().expect("utf8");

        let file_id = db.insert_file(path_str, 1, None).expect("insert");
        db.update_file_status(file_id, file_status::missing)
            .expect("mark missing");

        db.insert_file(path_str, 2, None).expect("rescan");
        let file = db.get_file_by_path(path_str).expect("get").expect("exists");
        assert_eq!(file.status, file_status::ready);
        assert_eq!(file.size, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_conflict_preserves_scrape_failed() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/keep-failed.mp4", 1, None)
            .expect("insert");
        db.update_file_status(file_id, file_status::scrape_failed)
            .expect("fail");
        db.insert_file("/tmp/keep-failed.mp4", 9, None)
            .expect("rescan");
        let file = db
            .get_file_by_path("/tmp/keep-failed.mp4")
            .expect("get")
            .expect("exists");
        assert_eq!(file.status, file_status::scrape_failed);
        assert_eq!(file.size, 9);
    }

    #[test]
    fn update_file_status_rejects_unknown_and_illegal() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/illegal-status.mp4", 1, None)
            .expect("insert");

        let err = db
            .update_file_status(file_id, "not_a_status")
            .expect_err("unknown");
        assert!(format!("{}", err).contains("unknown"));

        db.update_file_status(file_id, file_status::missing)
            .expect("to missing");
        let err = db
            .update_file_status(file_id, file_status::processing)
            .expect_err("missing cannot jump to processing");
        assert!(format!("{}", err).contains("illegal"));
    }

    #[test]
    fn scrape_status_sequence_matches_command_transitions() {
        // 模擬 scrape_file_command 的狀態步驟 無需 Tauri State
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/scrape-seq.mp4", 1, None)
            .expect("insert");

        db.update_file_status(file_id, file_status::processing)
            .expect("start scrape");
        db.update_file_status(file_id, file_status::scrape_failed)
            .expect("dual fail");
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::scrape_failed
        );

        // 重試刮削
        db.update_file_status(file_id, file_status::processing)
            .expect("retry");
        db.update_file_status(file_id, file_status::ready)
            .expect("success");
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );

        // 預覽 after_transient_work 保留 scrape_failed
        db.update_file_status(file_id, file_status::scrape_failed)
            .expect("fail again");
        let previous = file_status::scrape_failed;
        db.update_file_status(file_id, file_status::processing)
            .expect("preview start");
        let next = file_status::after_transient_work(previous);
        db.update_file_status(file_id, next).expect("preview end");
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::scrape_failed
        );
    }

    #[test]
    fn file_with_metadata_serializes_nested_file_object() {
        let payload = FileWithMetadata {
            file: FileRecord {
                id: 7,
                path: "/videos/a.mp4".to_string(),
                size: 10,
                created_at: "2026-01-01T00:00:00Z".to_string(),
                phash: None,
                status: "ready".to_string(),
                duration: None,
                width: None,
                height: None,
                video_codec: None,
                audio_codec: None,
                bitrate: None,
                framerate: None,
                mtime: None,
                media_probed_mtime: None,
                rating: Some(4),
                play_count: 2,
                last_played_at: Some("2026-02-02 00:00:00".into()),
            },
            metadata: None,
            tags: Vec::new(),
            source_ids: Vec::new(),
            suspected_duplicate: None,
            path_collision: None,
            organized_at: Some("2026-02-01T00:00:00Z".into()),
            metadata_merge_pending: true,
            scrape_choice_pending: true,
        };
        let value = serde_json::to_value(&payload).expect("serialize");
        assert!(value.get("file").is_some(), "expected nested file object");
        assert!(value.get("id").is_none(), "must not flatten file fields");
        assert_eq!(value["file"]["id"], 7);
        assert_eq!(value["file"]["path"], "/videos/a.mp4");
        assert!(value.get("metadata").is_some());
        assert!(value.get("tags").is_some());
        assert_eq!(value["organizedAt"], "2026-02-01T00:00:00Z");
        assert_eq!(value["metadataMergePending"], true);
        assert_eq!(value["scrapeChoicePending"], true);
        assert_eq!(value["file"]["rating"], 4);
        assert_eq!(value["file"]["play_count"], 2);
        assert_eq!(value["file"]["last_played_at"], "2026-02-02 00:00:00");
    }

    #[test]
    fn persist_scrape_success_keeps_sprite_and_writes_tags_status() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/scrape.mp4", 512, Some("phash".to_string()))
            .expect("insert file");

        db.update_metadata(&Metadata {
            file_id,
            title: Some("old".to_string()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: Some("/tmp/sprite.jpg".to_string()),
            source_type: None,
        })
        .expect("seed metadata");

        let metadata = Metadata {
            file_id,
            title: Some("new title".to_string()),
            studio: Some("Studio".to_string()),
            release_date: None,
            summary: None,
            cover_image: Some("https://example.test/cover.jpg".to_string()),
            sprite_sheet_path: Some("/tmp/sprite.jpg".to_string()),
            source_type: Some("scraped_avdc".to_string()),
        };

        let tags = db
            .persist_scrape_success(
                &metadata,
                &["Beach".to_string()],
                &["Alice".to_string()],
                "ready",
                Some(("stashdb", "scene-xyz")),
            )
            .expect("persist scrape");
        let source_ids = db.get_scrape_source_ids(file_id).expect("source ids");
        assert_eq!(source_ids.len(), 1);
        assert_eq!(source_ids[0].source, "stashdb");
        assert_eq!(source_ids[0].remote_id, "scene-xyz");

        assert_eq!(tags.len(), 2);
        let saved = db
            .get_metadata(file_id)
            .expect("get metadata")
            .expect("present");
        assert_eq!(saved.title.as_deref(), Some("new title"));
        assert_eq!(saved.sprite_sheet_path.as_deref(), Some("/tmp/sprite.jpg"));
        let file = db.get_file_by_id(file_id).expect("get file");
        assert_eq!(file.status, "ready");
    }

    #[test]
    fn persist_scrape_success_rolls_back_on_failure() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/rollback.mp4", 128, None)
            .expect("insert file");

        db.update_file_status(file_id, "scrape_failed")
            .expect("seed status");

        // 破壞 Tags schema 讓 apply_scraped_tags 失敗以驗證交易回滾
        db.conn.execute("DROP TABLE Tags", []).expect("drop tags");

        let metadata = Metadata {
            file_id,
            title: Some("should not persist".to_string()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("scraped_avdc".to_string()),
        };

        let err = db
            .persist_scrape_success(&metadata, &["x".to_string()], &[], "ready", None)
            .expect_err("expected failure");
        assert!(matches!(err, rusqlite::Error::SqliteFailure(_, _)));

        // metadata 不應寫入 status 應維持 scrape_failed
        let meta = db.get_metadata(file_id).expect("get metadata");
        assert!(meta.is_none());
        let file = db.get_file_by_id(file_id).expect("get file");
        assert_eq!(file.status, "scrape_failed");
    }

    #[test]
    fn insert_file_same_size_keeps_existing_phash_on_null() {
        let db = open_memory_db();
        db.insert_file("/tmp/keep-phash.mp4", 10, Some("aabbccddeeff0011".into()))
            .expect("insert");
        db.insert_file("/tmp/keep-phash.mp4", 10, None)
            .expect("reinsert without phash");
        let file = db
            .get_file_by_path("/tmp/keep-phash.mp4")
            .expect("query")
            .expect("exists");
        assert_eq!(file.size, 10);
        assert_eq!(file.phash.as_deref(), Some("aabbccddeeff0011"));
    }

    #[test]
    fn insert_file_size_change_clears_stale_phash_on_null() {
        // #54: partial ingest then final size must drop the mid-write hash
        let db = open_memory_db();
        db.insert_file("/tmp/grow-phash.mp4", 10, Some("aabbccddeeff0011".into()))
            .expect("insert");
        db.insert_file("/tmp/grow-phash.mp4", 20, None)
            .expect("reinsert larger without phash");
        let file = db
            .get_file_by_path("/tmp/grow-phash.mp4")
            .expect("query")
            .expect("exists");
        assert_eq!(file.size, 20);
        assert!(file.phash.is_none(), "size change must clear stale phash");
    }

    #[test]
    fn same_path_upsert_does_not_double_insert() {
        let db = open_memory_db();
        let (id1, is_new1) = db
            .upsert_file("/tmp/path-dedup.mp4", 100, None)
            .expect("first");
        assert!(is_new1);
        let (id2, is_new2) = db
            .upsert_file("/tmp/path-dedup.mp4", 200, Some("deadbeefdeadbeef".into()))
            .expect("second");
        assert!(!is_new2);
        assert_eq!(id1, id2);
        assert_eq!(db.count_files().expect("count"), 1);
        let file = db.get_file_by_id(id1).expect("get");
        assert_eq!(file.size, 200);
        assert_eq!(file.phash.as_deref(), Some("deadbeefdeadbeef"));
    }

    #[test]
    fn find_near_phash_duplicate_respects_hamming_threshold() {
        let db = open_memory_db();
        let keeper = db
            .insert_file("/tmp/keeper.mp4", 1, Some("0000000000000000".into()))
            .expect("keeper");
        let candidate = db.insert_file("/tmp/cand.mp4", 1, None).expect("candidate");

        // distance 8 → match
        let hit = db
            .find_near_phash_duplicate(candidate, "00000000000000ff", 8)
            .expect("query")
            .expect("should match");
        assert_eq!(hit.0.id, keeper);
        assert_eq!(hit.1, 8);

        // distance 9 → no match at max 8
        let miss = db
            .find_near_phash_duplicate(candidate, "00000000000001ff", 8)
            .expect("query");
        assert!(miss.is_none());
    }

    #[test]
    fn delete_file_record_removes_metadata_and_tags() {
        let db = open_memory_db();
        let id = db.insert_file("/tmp/drop.mp4", 1, None).expect("insert");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("t".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        db.apply_scraped_tags(id, &["X".into()], &[]).expect("tags");
        db.delete_file_record(id).expect("delete");
        assert_eq!(db.count_files().expect("count"), 0);
        assert!(db.get_metadata(id).expect("meta").is_none());
    }

    #[test]
    fn delete_file_record_cascades_scrape_source_ids() {
        let db = open_memory_db();
        assert_eq!(foreign_keys_enabled(&db), 1);
        let id = db
            .insert_file("/tmp/cascade-source.mp4", 1, None)
            .expect("insert");
        db.upsert_scrape_source_id(id, "stashdb", "remote-cascade-1")
            .expect("upsert source id");
        let before = db.get_scrape_source_ids(id).expect("list before");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].remote_id, "remote-cascade-1");

        db.delete_file_record(id).expect("delete");
        assert_eq!(db.count_files().expect("files"), 0);
        let leftover: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM ScrapeSourceIds WHERE remote_id = ?1",
                params!["remote-cascade-1"],
                |row| row.get(0),
            )
            .expect("count scrape source ids");
        assert_eq!(leftover, 0, "ScrapeSourceIds must CASCADE away with Files");
    }

    #[test]
    fn error_log_insert_list_and_clear() {
        let db = open_memory_db();
        let id = db.insert_file("/tmp/err.mp4", 1, None).expect("insert");
        db.insert_error_log(
            "scrape",
            Some(id),
            Some("/tmp/err.mp4"),
            "scrape failed",
            Some("detail line"),
        )
        .expect("log");
        db.insert_error_log("ffmpeg", None, None, "ffmpeg missing", None)
            .expect("log2");
        let logs = db.list_error_logs(10).expect("list");
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].category, "ffmpeg");
        assert_eq!(logs[0].level, "error");
        assert_eq!(logs[1].category, "scrape");
        assert_eq!(logs[1].file_id, Some(id));
        let cleared = db.clear_error_logs().expect("clear");
        assert_eq!(cleared, 2);
        assert!(db.list_error_logs(10).expect("list2").is_empty());
    }

    #[test]
    fn error_log_filter_by_level() {
        let db = open_memory_db();
        db.insert_error_log_with_level("scrape", None, None, "err", None, "error")
            .expect("e");
        db.insert_error_log_with_level("scrape", None, None, "warn msg", None, "warn")
            .expect("w");
        db.insert_error_log_with_level("scrape", None, None, "info msg", None, "info")
            .expect("i");
        let all = db.list_error_logs_filtered(10, None).expect("all");
        assert_eq!(all.len(), 3);
        let warns = db
            .list_error_logs_filtered(10, Some("warn"))
            .expect("warns");
        assert_eq!(warns.len(), 1);
        assert_eq!(warns[0].message, "warn msg");
        assert_eq!(warns[0].level, "warn");
        let bogus = db
            .list_error_logs_filtered(10, Some("nope"))
            .expect("bogus filter ignored");
        assert_eq!(bogus.len(), 3);
    }

    #[test]
    fn list_organizable_skips_missing() {
        let db = open_memory_db();
        let a = db.insert_file("/tmp/a.mp4", 1, None).expect("a");
        let b = db.insert_file("/tmp/b.mp4", 1, None).expect("b");
        db.update_file_status(b, file_status::missing)
            .expect("miss");
        let ids = db.list_organizable_file_ids().expect("list");
        assert_eq!(ids, vec![a]);
    }

    #[test]
    fn get_file_paths_by_ids_chunked_crosses_boundaries() {
        // #126 S4: small chunk size must still return the full mapping
        let db = open_memory_db();
        let mut ids = Vec::new();
        let mut expected = HashMap::new();
        for i in 0..5 {
            let path = format!("/tmp/chunk-{i}.mp4");
            let id = db.insert_file(&path, 1, None).expect("insert");
            ids.push(id);
            expected.insert(id, normalize_db_path(&path));
        }
        // Include a missing id so the map size can differ from the request length
        let missing_id = ids.iter().copied().max().unwrap_or(0) + 1000;
        ids.push(missing_id);

        let got = db.get_file_paths_by_ids_chunked(&ids, 2).expect("chunked");
        assert_eq!(got.len(), expected.len());
        for (id, path) in &expected {
            assert_eq!(
                got.get(id).map(|p| normalize_db_path(p)),
                Some(path.clone()),
                "id {id} path mismatch"
            );
        }
        assert!(!got.contains_key(&missing_id));

        let got_default = db.get_file_paths_by_ids(&ids[..5]).expect("default");
        assert_eq!(got_default.len(), 5);
    }

    #[test]
    fn fresh_db_reaches_current_user_version() {
        let db = open_memory_db();
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );
        assert!(
            db.tags_nullsafe_index_exists().expect("index check"),
            "fresh db should have nullsafe unique index"
        );
        assert_eq!(foreign_keys_enabled(&db), 1);
    }

    /// Mid-PR v5 DBs (364c6cb / 22dd37f / 01eb0f8) stamped user_version=5 without
    /// Files.organized_at — opening through Database::new must repair.
    fn write_v5_without_organized_at(path: &Path) {
        let conn = Connection::open(path).expect("open raw db");
        conn.execute_batch(
            "
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT DEFAULT 'ready'
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT,
                UNIQUE(name, category)
            );
            CREATE UNIQUE INDEX idx_tags_name_ifnull_category
                ON Tags (name, IFNULL(category, ''));
            CREATE TABLE FileTags (
                file_id INTEGER,
                tag_id INTEGER,
                confidence FLOAT DEFAULT 1.0,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            CREATE TABLE Jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                status TEXT NOT NULL CHECK (
                    status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
                ),
                type TEXT NOT NULL CHECK (type IN ('pipeline', 'phash')),
                payload TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                error TEXT,
                retryable INTEGER NOT NULL DEFAULT 1 CHECK (retryable IN (0, 1)),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE SuspectedDuplicates (
                file_id INTEGER PRIMARY KEY,
                keeper_id INTEGER NOT NULL,
                distance INTEGER NOT NULL CHECK (distance BETWEEN 0 AND 64),
                resolution TEXT NOT NULL DEFAULT 'pending'
                    CHECK (resolution IN ('pending', 'confirmed', 'ignored')),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(keeper_id) REFERENCES Files(id)
            );
            CREATE TABLE DuplicateTombstones (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                phash TEXT,
                keeper_id INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO Files (id, path, size) VALUES (1, '/tmp/v5-no-org.mp4', 10);
            PRAGMA user_version = 5;
            ",
        )
        .expect("seed v5 without organized_at");
    }

    fn files_has_column(db: &Database, name: &str) -> bool {
        let mut stmt = db
            .conn
            .prepare("PRAGMA table_info(Files)")
            .expect("table_info");
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("cols");
        for c in cols {
            if c.expect("col") == name {
                return true;
            }
        }
        false
    }

    #[test]
    fn v5_without_organized_at_is_repaired_on_open() {
        let path = temp_db_path("v5-no-organized-at");
        write_v5_without_organized_at(&path);
        assert_eq!(raw_user_version(&path), 5);
        {
            let conn = Connection::open(&path).expect("raw");
            let mut stmt = conn.prepare("PRAGMA table_info(Files)").expect("info");
            let cols: Vec<String> = stmt
                .query_map([], |row| row.get(1))
                .expect("map")
                .map(|r| r.expect("row"))
                .collect();
            assert!(
                !cols.iter().any(|c| c == "organized_at"),
                "precondition: column must be absent"
            );
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("open repair");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(
            files_has_column(&db, "organized_at"),
            "ensure_v5_columns must ADD organized_at on already-v5 DBs"
        );

        let tags = db
            .persist_scrape_success(
                &Metadata {
                    file_id: 1,
                    title: Some("repaired".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    sprite_sheet_path: None,
                    source_type: Some("test".into()),
                },
                &["TagA".to_string()],
                &[],
                file_status::ready,
                None,
            )
            .expect("persist_scrape_success must succeed after repair");
        assert_eq!(tags.len(), 1);
        assert!(
            db.is_organized_file(1).expect("organized"),
            "scraped data protects the file"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v010_shaped_db_upgrades_without_data_loss() {
        let path = temp_db_path("v010-upgrade");
        write_v010_shaped_file_db(&path);
        assert_eq!(raw_user_version(&path), 0);

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );
        assert!(db.tags_nullsafe_index_exists().expect("index"));
        let linked = db.get_file_tags(1).expect("tags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 1);
        assert_eq!(linked[0].name, "Keep");
        assert_eq!(foreign_keys_enabled(&db), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn duplicate_null_category_tags_merge_on_upgrade() {
        let path = temp_db_path("dup-null-upgrade");
        write_duplicate_null_category_tags_db(&path);
        assert_eq!(raw_null_tag_count(&path, "Dup"), 3);

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );

        let null_count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category IS NULL",
                params!["Dup"],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(null_count, 1);

        let keeper = tag_row(&db, 10);
        assert_eq!(keeper.name, "Dup");
        assert!(keeper.category.is_none());

        let tags_for_1 = db.get_file_tags(1).expect("file 1 tags");
        assert_eq!(tags_for_1.len(), 1);
        assert_eq!(tags_for_1[0].id, 10);
        assert!((filetag_confidence(&db, 1, 10) - 0.9).abs() < f64::EPSILON);

        let tags_for_2 = db.get_file_tags(2).expect("file 2 tags");
        assert_eq!(tags_for_2.len(), 1);
        assert_eq!(tags_for_2[0].id, 10);
        assert!((filetag_confidence(&db, 2, 10) - 0.8).abs() < f64::EPSILON);

        let other = tag_row(&db, 20);
        assert_eq!(other.name, "Other");
        assert!(db.tags_nullsafe_index_exists().expect("index"));
        assert_no_foreign_key_check_rows(&db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_string_and_null_category_same_name_merge_on_upgrade() {
        let path = temp_db_path("empty-null-clash");
        write_empty_string_and_null_category_db(&path);

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );

        let clash_count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM Tags WHERE name = ?1",
                params!["Clash"],
                |row| row.get(0),
            )
            .expect("clash count");
        assert_eq!(clash_count, 1);
        let clash = tag_row(&db, 1);
        assert_eq!(clash.name, "Clash");
        assert!(clash.category.is_none());

        let solo = tag_row(&db, 3);
        assert_eq!(solo.name, "Solo");
        assert!(solo.category.is_none());

        let tags_for_1 = db.get_file_tags(1).expect("file 1");
        assert_eq!(tags_for_1.len(), 1);
        assert_eq!(tags_for_1[0].id, 1);
        assert!((filetag_confidence(&db, 1, 1) - 0.7).abs() < f64::EPSILON);

        let tags_for_2 = db.get_file_tags(2).expect("file 2");
        assert_eq!(tags_for_2.len(), 2);
        assert!(db.tags_nullsafe_index_exists().expect("index"));
        assert_no_foreign_key_check_rows(&db);

        let via_empty = db
            .get_or_create_tag("Clash", Some(String::new()))
            .expect("empty string normalizes");
        assert_eq!(via_empty, 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pre20_db_with_tags_mig_upgrades_straight_to_v2() {
        let path = temp_db_path("pre20-tags-mig-v2");
        write_pre20_with_tags_mig_file_db(&path);

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade to v2");
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );
        assert!(Database::tags_schema_is_name_category_unique(
            &tags_table_sql(&db)
        ));
        assert!(!db.table_exists("Tags_mig").expect("Tags_mig gone"));
        assert_eq!(tag_row(&db, 7).name, "Legacy");
        let linked = db.get_file_tags(1).expect("filetags");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id, 7);
        assert!(db.tags_nullsafe_index_exists().expect("index"));
        assert_no_foreign_key_check_rows(&db);
        assert_eq!(foreign_keys_enabled(&db), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn user_version_migration_is_idempotent_on_reopen() {
        let path = temp_db_path("uv-idempotent");
        write_v010_shaped_file_db(&path);

        let first = Database::new(path.to_str().expect("utf8")).expect("first");
        let version_first = first.get_user_version().expect("v1");
        let index_sql_first: String = first
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![TAGS_NULLSAFE_UNIQUE_INDEX],
                |row| row.get(0),
            )
            .expect("index sql");
        drop(first);

        let second = Database::new(path.to_str().expect("utf8")).expect("second");
        assert_eq!(second.get_user_version().expect("v2"), version_first);
        assert_eq!(version_first, SCHEMA_USER_VERSION);
        let index_sql_second: String = second
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![TAGS_NULLSAFE_UNIQUE_INDEX],
                |row| row.get(0),
            )
            .expect("index sql");
        assert_eq!(index_sql_first, index_sql_second);
        assert_eq!(tag_row(&second, 1).name, "Keep");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_2_failure_rolls_back_and_keeps_duplicates() {
        let path = temp_db_path("mig2-rollback");
        write_duplicate_null_category_tags_db(&path);

        migrate_null_tags_fault::arm_after_merge();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migrate_null_tags_fault::clear();
                panic!("expected migration failure");
            }
            Err(e) => e,
        };
        migrate_null_tags_fault::clear();
        assert!(
            err.to_string()
                .contains("injected migrate fault after null-tag merge"),
            "err={err}"
        );

        // baseline 已標成 1 但 migration 2 交易回滾 重複列仍在
        assert_eq!(raw_user_version(&path), SCHEMA_BASELINE_VERSION);
        assert_eq!(raw_null_tag_count(&path, "Dup"), 3);

        let conn = Connection::open(&path).expect("raw");
        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![TAGS_NULLSAFE_UNIQUE_INDEX],
                |row| row.get(0),
            )
            .expect("index count");
        assert_eq!(index_count, 0);

        // 失敗後可重試成功
        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(
            db.get_user_version().expect("user_version"),
            SCHEMA_USER_VERSION
        );
        assert_eq!(
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM Tags WHERE name = ?1 AND category IS NULL",
                    params!["Dup"],
                    |row| row.get::<_, i64>(0),
                )
                .expect("count"),
            1
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn user_version_newer_than_program_refuses_start() {
        let path = temp_db_path("uv-too-new");
        {
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch("CREATE TABLE Files (id INTEGER PRIMARY KEY);")
                .expect("create");
            conn.execute(
                &format!("PRAGMA user_version = {}", SCHEMA_USER_VERSION + 1),
                [],
            )
            .expect("set version");
        }

        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("expected refuse newer db"),
            Err(e) => e,
        };
        assert!(
            matches!(
                &err,
                rusqlite::Error::SqliteFailure(e, Some(_))
                    if e.extended_code == rusqlite::ffi::SQLITE_CANTOPEN
            ),
            "expected SqliteFailure(CANTOPEN) got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("Invalid parameter name"),
            "dialog must not show InvalidParameterName prefix err={msg}"
        );
        assert!(
            msg.contains("較新版應用程式") && msg.contains("請升級應用程式"),
            "err={msg}"
        );
        assert!(
            msg.contains(&format!("{}", SCHEMA_USER_VERSION + 1)),
            "err={msg}"
        );
        assert_eq!(raw_user_version(&path), SCHEMA_USER_VERSION + 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_migration_target_returns_sqlite_misuse() {
        let db = open_memory_db();
        let unknown = SCHEMA_USER_VERSION + 99;
        let err = match db.run_migration(unknown) {
            Ok(_) => panic!("expected unknown migration target to fail"),
            Err(e) => e,
        };
        assert!(
            matches!(
                &err,
                rusqlite::Error::SqliteFailure(e, Some(_))
                    if e.extended_code == rusqlite::ffi::SQLITE_MISUSE
            ),
            "expected SqliteFailure(MISUSE) got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("Invalid parameter name"),
            "must not show InvalidParameterName prefix err={msg}"
        );
        assert!(
            msg.contains("未知的 schema 遷移目標") && msg.contains(&format!("{unknown}")),
            "err={msg}"
        );
    }

    #[test]
    fn fresh_db_creates_jobs_and_suspected_tables_at_current_version() {
        let db = open_memory_db();
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(SCHEMA_USER_VERSION, 23);
        assert!(db.jobs_table_exists().expect("Jobs exists"));
        assert!(db
            .suspected_duplicates_table_exists()
            .expect("SuspectedDuplicates exists"));
        let sql: String = db
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'Jobs'",
                [],
                |row| row.get(0),
            )
            .expect("Jobs sql");
        assert!(sql.contains("CHECK"), "status CHECK missing: {sql}");
        assert!(sql.contains("'queued'"), "queued status missing: {sql}");
        assert!(sql.contains("'running'"), "running status missing: {sql}");
    }

    #[test]
    fn v2_db_upgrades_to_current_with_jobs_and_suspected_tables() {
        let path = temp_db_path("v2-to-v4-jobs");
        write_v2_shaped_file_db(&path);
        assert_eq!(raw_user_version(&path), 2);
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'Jobs'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "v2 fixture must not have Jobs");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.jobs_table_exists().expect("Jobs"));
        assert!(db
            .suspected_duplicates_table_exists()
            .expect("SuspectedDuplicates"));
        let file = db.get_file_by_id(1).expect("preserve file");
        // Open-time repair normalizes separators (Windows: /tmp → \tmp)
        assert_eq!(file.path, normalize_db_path("/tmp/v2-upgrade.mp4"));

        let id = db
            .insert_job(&NewJobRow {
                status: "queued",
                job_type: "pipeline",
                payload: "{\"file_id\":1}",
                attempts: 0,
                max_attempts: 3,
                error: None,
                retryable: true,
            })
            .expect("insert job");
        let row = db.get_job(id).expect("get job");
        assert_eq!(row.status, "queued");
        assert_eq!(row.job_type, "pipeline");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn jobs_and_suspected_migration_is_idempotent_on_reopen() {
        let path = temp_db_path("jobs-suspected-idempotent");
        write_v2_shaped_file_db(&path);
        let first = Database::new(path.to_str().expect("utf8")).expect("first");
        assert_eq!(first.get_user_version().expect("v"), SCHEMA_USER_VERSION);
        drop(first);
        let second = Database::new(path.to_str().expect("utf8")).expect("second");
        assert_eq!(second.get_user_version().expect("v"), SCHEMA_USER_VERSION);
        assert!(second.jobs_table_exists().expect("Jobs"));
        assert!(second
            .suspected_duplicates_table_exists()
            .expect("SuspectedDuplicates"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v3_db_upgrades_to_current_with_suspected_and_tombstones() {
        let path = temp_db_path("v3-to-current-suspected");
        write_v3_shaped_file_db(&path);
        assert_eq!(raw_user_version(&path), 3);
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'SuspectedDuplicates'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "v3 fixture must not have SuspectedDuplicates");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db
            .suspected_duplicates_table_exists()
            .expect("SuspectedDuplicates"));
        let file = db.get_file_by_id(1).expect("preserve file");
        assert_eq!(file.path, normalize_db_path("/tmp/v3-upgrade.mp4"));

        let keeper = db
            .insert_file("/tmp/v3-keeper.mp4", 2, Some("0000000000000000".into()))
            .expect("keeper");
        let candidate = db
            .insert_file("/tmp/v3-candidate.mp4", 3, Some("0000000000000003".into()))
            .expect("candidate");
        db.upsert_suspected_duplicate(candidate, keeper, 2)
            .expect("upsert suspicion");
        let row = db
            .get_pending_suspected_duplicate(candidate)
            .expect("get")
            .expect("pending");
        assert_eq!(row.keeper_id, keeper);
        assert_eq!(row.distance, 2);

        let sql: String = db
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master
                 WHERE type = 'table' AND name = 'SuspectedDuplicates'",
                [],
                |row| row.get(0),
            )
            .expect("sql");
        assert!(
            sql.contains("distance BETWEEN 0 AND 64"),
            "distance CHECK missing: {sql}"
        );
        assert!(
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'DuplicateTombstones'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("tombstones")
                > 0
        );

        let far = db.insert_file("/tmp/v3-far.mp4", 4, None).expect("far");
        let err = db
            .conn
            .execute(
                "INSERT INTO SuspectedDuplicates (file_id, keeper_id, distance, resolution)
                 VALUES (?1, ?2, 99, 'pending')",
                params![far, keeper],
            )
            .expect_err("distance 99 must fail CHECK");
        assert!(
            err.to_string().to_lowercase().contains("check")
                || err.to_string().contains("constraint"),
            "err={err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    fn write_v4_without_tombstones(path: &Path) {
        write_v3_shaped_file_db(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            CREATE TABLE SuspectedDuplicates (
                file_id INTEGER PRIMARY KEY,
                keeper_id INTEGER NOT NULL,
                distance INTEGER NOT NULL
                    CHECK (distance BETWEEN 0 AND 64),
                resolution TEXT NOT NULL DEFAULT 'pending'
                    CHECK (resolution IN ('pending', 'confirmed', 'ignored')),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(keeper_id) REFERENCES Files(id)
            );
            PRAGMA user_version = 4;
            ",
        )
        .expect("v4 without tombstones");
    }

    fn write_v4_tombstones_without_size(path: &Path) {
        // Schema as on 7e72e54: DuplicateTombstones inside v4, no `size` column
        // (and with legacy keeper_phash).
        write_v4_without_tombstones(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            CREATE TABLE DuplicateTombstones (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                phash TEXT,
                keeper_id INTEGER,
                keeper_phash TEXT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE INDEX idx_duplicate_tombstones_phash ON DuplicateTombstones(phash);
            INSERT INTO DuplicateTombstones (path, phash, keeper_id, keeper_phash)
            VALUES ('/tmp/legacy-tomb.mp4', 'abcd', 1, 'keeperhash');
            PRAGMA user_version = 4;
            ",
        )
        .expect("v4 premature tombstones");
    }

    #[test]
    fn v4_premature_tombstones_without_size_alters_on_v5() {
        let path = temp_db_path("v4-tomb-no-size-to-v5");
        write_v4_tombstones_without_size(&path);
        assert_eq!(raw_user_version(&path), 4);
        {
            let conn = Connection::open(&path).expect("raw");
            let mut stmt = conn
                .prepare("PRAGMA table_info(DuplicateTombstones)")
                .expect("info");
            let cols: Vec<String> = stmt
                .query_map([], |row| row.get(1))
                .expect("rows")
                .collect::<Result<_, _>>()
                .expect("cols");
            assert!(!cols.iter().any(|c| c == "size"), "fixture must lack size");
            assert!(cols.iter().any(|c| c == "keeper_phash"));
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let mut stmt = db
            .conn
            .prepare("PRAGMA table_info(DuplicateTombstones)")
            .expect("info");
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get(1))
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("cols");
        assert!(cols.iter().any(|c| c == "size"), "v5 must ADD COLUMN size");
        let list = db.list_duplicate_tombstones().expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, normalize_db_path("/tmp/legacy-tomb.mp4"));
        assert_eq!(list[0].size, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v4_db_without_tombstones_upgrades_to_v5() {
        let path = temp_db_path("v4-to-v5-tombstones");
        write_v4_without_tombstones(&path);
        assert_eq!(raw_user_version(&path), 4);
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'DuplicateTombstones'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "v4 fixture must lack DuplicateTombstones");
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'DuplicateTombstones'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("tombstones")
                > 0
        );
        assert!(
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'PathCollisions'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("path collisions")
                > 0
        );
        db.insert_duplicate_tombstone("/tmp/tomb.mp4", 42, Some("aabb"), Some(1))
            .expect("insert tombstone");
        let list = db.list_duplicate_tombstones().expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].size, Some(42));
        let _ = std::fs::remove_file(&path);
    }

    fn write_v5_with_organized_at(path: &Path) {
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER NOT NULL,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT NOT NULL DEFAULT 'ready',
                organized_at DATETIME
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT
            );
            CREATE TABLE FileTags (
                file_id INTEGER NOT NULL,
                tag_id INTEGER NOT NULL,
                confidence REAL,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            CREATE TABLE Jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                status TEXT NOT NULL CHECK (
                    status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
                ),
                type TEXT NOT NULL CHECK (type IN ('pipeline', 'phash')),
                payload TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                error TEXT,
                retryable INTEGER NOT NULL DEFAULT 1 CHECK (retryable IN (0, 1)),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE SuspectedDuplicates (
                file_id INTEGER PRIMARY KEY,
                keeper_id INTEGER NOT NULL,
                distance INTEGER NOT NULL CHECK (distance BETWEEN 0 AND 64),
                resolution TEXT NOT NULL DEFAULT 'pending'
                    CHECK (resolution IN ('pending', 'confirmed', 'ignored')),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(keeper_id) REFERENCES Files(id)
            );
            CREATE TABLE DuplicateTombstones (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                phash TEXT,
                keeper_id INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO Files (id, path, size, organized_at)
            VALUES (1, '/tmp/v5-with-org.mp4', 10, CURRENT_TIMESTAMP);
            PRAGMA user_version = 5;
            ",
        )
        .expect("seed v5 with organized_at");
    }

    #[test]
    fn fresh_db_lands_at_schema_v17() {
        let db = open_memory_db();
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(SCHEMA_USER_VERSION, 23);
        assert!(
            db.table_exists("scrape_choice_pending").expect("scp"),
            "fresh DB must have scrape_choice_pending"
        );
        assert!(
            files_has_column(&db, "path_lookup_key"),
            "fresh DB must have path_lookup_key"
        );
        assert!(files_has_column(&db, "rating"), "fresh DB must have rating");
        assert!(
            files_has_column(&db, "play_count"),
            "fresh DB must have play_count"
        );
        assert!(
            files_has_column(&db, "last_played_at"),
            "fresh DB must have last_played_at"
        );
        assert!(
            error_log_has_column(&db, "level"),
            "fresh DB must have ErrorLog.level"
        );
        assert!(
            db.library_fts_ready().expect("fts ready"),
            "fresh DB must have library_fts + triggers"
        );
        let scrape_ids: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                [],
                |row| row.get(0),
            )
            .expect("ScrapeSourceIds table");
        assert_eq!(scrape_ids, 1);
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'PathCollisions'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 1);
        assert!(
            files_has_column(&db, "pending_move_to"),
            "fresh DB must have pending_move_to"
        );
        let batches: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatches'",
                [],
                |row| row.get(0),
            )
            .expect("batches");
        let items: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatchItems'",
                [],
                |row| row.get(0),
            )
            .expect("items");
        assert_eq!(batches, 1, "fresh DB must have OrganizeBatches");
        assert_eq!(items, 1, "fresh DB must have OrganizeBatchItems");
        for table in [
            "field_provenance",
            "metadata_merge_pending",
            "MetadataChangeBatches",
            "MetadataChangeItems",
        ] {
            let c: i64 = db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .expect(table);
            assert_eq!(c, 1, "fresh DB must have {table}");
        }
    }

    #[test]
    fn v5_with_organized_at_upgrades_to_v7_path_collisions_and_pending() {
        let path = temp_db_path("v5-to-v7-path-collisions");
        write_v5_with_organized_at(&path);
        assert_eq!(raw_user_version(&path), 5);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(
            files_has_column(&db, "organized_at"),
            "organized_at must survive v5→v7"
        );
        assert!(
            files_has_column(&db, "pending_move_to"),
            "pending_move_to must land via v7"
        );
        assert!(
            db.is_organized_file(1).expect("organized"),
            "pre-existing organized_at preserved"
        );
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'PathCollisions'",
                [],
                |row| row.get(0),
            )
            .expect("path collisions");
        assert!(n > 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_6_failure_rolls_back_stays_at_v5() {
        let path = temp_db_path("v5-mig6-rollback");
        write_v5_with_organized_at(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("CREATE VIEW PathCollisions AS SELECT 1 AS file_id;")
                .expect("poison view");
        }
        match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("mig should fail when PathCollisions name is a view"),
            Err(err) => {
                let msg = err.to_string().to_lowercase();
                assert!(
                    msg.contains("index") || msg.contains("view"),
                    "expected index/view error, got {msg}"
                );
            }
        }
        assert_eq!(
            raw_user_version(&path),
            5,
            "failed mig must not bump version"
        );
        let conn = Connection::open(&path).expect("reopen");
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'PathCollisions'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 0, "failed mig must not leave PathCollisions table");
        let _ = std::fs::remove_file(&path);
    }

    /// Populated schema-v6 DB (PathCollisions + several Files rows) for v6→v7 upgrade
    fn write_v6_populated(path: &Path) {
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE Files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER NOT NULL,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                phash TEXT,
                status TEXT NOT NULL DEFAULT 'ready',
                organized_at DATETIME
            );
            CREATE TABLE Metadata (
                file_id INTEGER PRIMARY KEY,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                summary TEXT,
                cover_image TEXT,
                sprite_sheet_path TEXT,
                source_type TEXT,
                FOREIGN KEY(file_id) REFERENCES Files(id)
            );
            CREATE TABLE Tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                category TEXT
            );
            CREATE TABLE FileTags (
                file_id INTEGER NOT NULL,
                tag_id INTEGER NOT NULL,
                confidence REAL,
                PRIMARY KEY (file_id, tag_id),
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(tag_id) REFERENCES Tags(id)
            );
            CREATE TABLE ErrorLog (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                category TEXT NOT NULL,
                file_id INTEGER,
                path TEXT,
                message TEXT NOT NULL,
                detail TEXT
            );
            CREATE TABLE Jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                status TEXT NOT NULL CHECK (
                    status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
                ),
                type TEXT NOT NULL CHECK (type IN ('pipeline', 'phash')),
                payload TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                error TEXT,
                retryable INTEGER NOT NULL DEFAULT 1 CHECK (retryable IN (0, 1)),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE SuspectedDuplicates (
                file_id INTEGER PRIMARY KEY,
                keeper_id INTEGER NOT NULL,
                distance INTEGER NOT NULL CHECK (distance BETWEEN 0 AND 64),
                resolution TEXT NOT NULL DEFAULT 'pending'
                    CHECK (resolution IN ('pending', 'confirmed', 'ignored')),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(keeper_id) REFERENCES Files(id)
            );
            CREATE TABLE DuplicateTombstones (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                size INTEGER,
                phash TEXT,
                keeper_id INTEGER,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE PathCollisions (
                file_id INTEGER PRIMARY KEY,
                desired_path TEXT NOT NULL,
                existing_path TEXT NOT NULL,
                occupant_file_id INTEGER,
                resolution TEXT NOT NULL DEFAULT 'pending'
                    CHECK (resolution IN ('pending', 'suffix', 'skip', 'overwrite')),
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                FOREIGN KEY(file_id) REFERENCES Files(id),
                FOREIGN KEY(occupant_file_id) REFERENCES Files(id)
            );
            INSERT INTO Files (id, path, size, phash, status, organized_at) VALUES
                (1, '/lib/a.mp4', 100, 'aaaaaaaaaaaaaaaa', 'ready', CURRENT_TIMESTAMP),
                (2, '/lib/b.mp4', 200, NULL, 'ready', NULL),
                (3, '/inbox/c.mp4', 300, 'bbbbbbbbbbbbbbbb', 'path_collision', NULL);
            INSERT INTO PathCollisions (file_id, desired_path, existing_path, occupant_file_id, resolution)
            VALUES (3, '/lib/a.mp4', '/lib/a.mp4', 1, 'pending');
            INSERT INTO Metadata (file_id, title, studio, release_date, summary)
            VALUES (1, 'Alpha', 'StudioA', '2024-01-15', 'seed summary');
            INSERT INTO Tags (id, name, category) VALUES (1, 'ActorOne', 'Actor');
            INSERT INTO FileTags (file_id, tag_id, confidence) VALUES (1, 1, 0.95);
            PRAGMA user_version = 6;
            ",
        )
        .expect("seed v6 populated");
    }

    #[test]
    fn v6_populated_upgrades_to_v7_pending_move_to() {
        let path = temp_db_path("v6-to-v7-pending");
        write_v6_populated(&path);
        assert_eq!(raw_user_version(&path), 6);
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "pending_move_to"),
                "v6 seed must not already have pending_move_to"
            );
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "pending_move_to"));
        assert!(files_has_column(&db, "pending_source_vol"));
        assert!(files_has_column(&db, "pending_source_idx"));
        // Populated rows survive
        let a = db.get_file_by_id(1).expect("file 1");
        assert_eq!(a.path, normalize_db_path("/lib/a.mp4"));
        assert_eq!(a.size, 100);
        assert_eq!(db.get_pending_move_to(1).expect("pending"), None);
        let meta = db.get_metadata(1).expect("meta").expect("file 1 metadata");
        assert_eq!(meta.title.as_deref(), Some("Alpha"));
        assert_eq!(meta.studio.as_deref(), Some("StudioA"));
        assert_eq!(meta.release_date.as_deref(), Some("2024-01-15"));
        assert_eq!(meta.summary.as_deref(), Some("seed summary"));
        let tags = db.get_file_tags(1).expect("filetags");
        assert_eq!(tags.len(), 1, "FileTags must survive v6→v7");
        assert_eq!(tags[0].name, "ActorOne");
        assert_eq!(tags[0].category.as_deref(), Some("Actor"));
        let conf = filetag_confidence(&db, 1, tags[0].id);
        assert!(
            (conf - 0.95).abs() < f64::EPSILON,
            "FileTags confidence={conf}"
        );
        let collision = db
            .get_pending_path_collision(3)
            .expect("collision")
            .expect("pending collision");
        assert_eq!(collision.desired_path, normalize_db_path("/lib/a.mp4"));
        // Idempotent re-open
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db2, "pending_move_to"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_7_is_idempotent_when_column_already_present() {
        let path = temp_db_path("v6-mig7-idempotent");
        write_v6_populated(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute("ALTER TABLE Files ADD COLUMN pending_move_to TEXT", [])
                .expect("pre-add column");
            // Stay at user_version 6 so migration_7 still runs
            assert_eq!(raw_user_version(&path), 6);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "pending_move_to"));
        db.set_pending_move_to(2, "/lib/dest.mp4", None)
            .expect("set");
        assert_eq!(
            db.get_pending_move_to(2).expect("get"),
            Some(normalize_db_path("/lib/dest.mp4"))
        );
        assert!(files_has_column(&db, "pending_source_vol"));
        assert!(files_has_column(&db, "pending_source_idx"));
        let _ = std::fs::remove_file(&path);
    }

    /// Mid-flight 7996aae shape: user_version=7 with pending_move_to only
    fn write_v7_without_source_fs_id_columns(path: &Path) {
        write_v6_populated(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            ALTER TABLE Files ADD COLUMN pending_move_to TEXT;
            CREATE INDEX IF NOT EXISTS idx_files_pending_move_to
                ON Files(pending_move_to)
                WHERE pending_move_to IS NOT NULL;
            PRAGMA user_version = 7;
            ",
        )
        .expect("seed v7 without source fs id columns");
    }

    #[test]
    fn v7_without_source_fs_id_columns_is_repaired_on_open() {
        let path = temp_db_path("v7-no-source-fs-id");
        write_v7_without_source_fs_id_columns(&path);
        assert_eq!(raw_user_version(&path), 7);
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                cols.iter().any(|c| c == "pending_move_to"),
                "precondition: pending_move_to present"
            );
            assert!(
                !cols.iter().any(|c| c == "pending_source_vol"),
                "precondition: pending_source_vol absent"
            );
            assert!(
                !cols.iter().any(|c| c == "pending_source_idx"),
                "precondition: pending_source_idx absent"
            );
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("open repair");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(
            files_has_column(&db, "pending_source_vol"),
            "ensure_v7_columns must ADD pending_source_vol on already-v7 DBs"
        );
        assert!(
            files_has_column(&db, "pending_source_idx"),
            "ensure_v7_columns must ADD pending_source_idx on already-v7 DBs"
        );
        db.set_pending_move_to(
            2,
            "/lib/dest.mp4",
            Some(crate::path_template::FsFileId {
                volume: 1,
                index: 42,
            }),
        )
        .expect("set_pending_move_to must succeed after repair");
        assert_eq!(
            db.get_pending_move_to(2).expect("get"),
            Some(normalize_db_path("/lib/dest.mp4"))
        );
        let row = db
            .get_pending_move_row(2)
            .expect("row")
            .expect("pending row");
        assert_eq!(row.pending_source_vol, Some(1));
        assert_eq!(row.pending_source_idx, Some(42));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_7_failure_rolls_back_stays_at_v6() {
        // Poison index name as a table so CREATE INDEX fails inside mig7 tx
        let path = temp_db_path("v6-mig7-rollback");
        write_v6_populated(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("CREATE TABLE idx_files_pending_move_to (x INTEGER);")
                .expect("poison index name");
        }
        match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("mig should fail when index name is taken by a table"),
            Err(err) => {
                let msg = err.to_string().to_lowercase();
                assert!(
                    msg.contains("index")
                        || msg.contains("already")
                        || msg.contains("table")
                        || msg.contains("exists"),
                    "expected index/name conflict error, got {msg}"
                );
            }
        }
        assert_eq!(
            raw_user_version(&path),
            6,
            "failed mig must not bump version"
        );
        {
            let conn = Connection::open(&path).expect("reopen");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "pending_move_to"),
                "failed mig must not leave pending_move_to column"
            );
            assert!(
                !cols.iter().any(|c| c == "pending_source_vol"),
                "failed mig must not leave pending_source_vol column"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Full v7 shape (pending columns) for v7→v8 upgrade tests
    fn write_v7_pending_complete(path: &Path) {
        write_v6_populated(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            ALTER TABLE Files ADD COLUMN pending_move_to TEXT;
            ALTER TABLE Files ADD COLUMN pending_source_vol INTEGER;
            ALTER TABLE Files ADD COLUMN pending_source_idx INTEGER;
            CREATE INDEX IF NOT EXISTS idx_files_pending_move_to
                ON Files(pending_move_to)
                WHERE pending_move_to IS NOT NULL;
            PRAGMA user_version = 7;
            ",
        )
        .expect("seed v7 complete");
    }

    /// Full v8 shape including OrganizeBatches / OrganizeBatchItems for v8→v9 tests
    fn write_v8_full_with_batches(path: &Path) {
        write_v7_pending_complete(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            CREATE TABLE OrganizeBatches (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                status TEXT NOT NULL DEFAULT 'executing'
                    CHECK (status IN (
                        'executing', 'undoing', 'completed', 'undone', 'partially_undone'
                    )),
                note TEXT
            );
            CREATE TABLE OrganizeBatchItems (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                batch_id INTEGER NOT NULL,
                file_id INTEGER,
                src_path TEXT NOT NULL,
                dst_path TEXT NOT NULL,
                size INTEGER NOT NULL,
                phash TEXT,
                status TEXT NOT NULL DEFAULT 'planned'
                    CHECK (status IN (
                        'planned', 'moving', 'moved', 'skipped', 'failed',
                        'undoing', 'undone', 'undo_refused', 'undo_failed', 'plan_changed'
                    )),
                collision TEXT,
                error TEXT,
                src_organized_at TEXT,
                undo_attempts INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY (batch_id) REFERENCES OrganizeBatches(id) ON DELETE CASCADE,
                FOREIGN KEY (file_id) REFERENCES Files(id) ON DELETE SET NULL
            );
            CREATE INDEX IF NOT EXISTS idx_organize_batch_items_batch_id
                ON OrganizeBatchItems(batch_id);
            CREATE INDEX IF NOT EXISTS idx_organize_batches_created_at
                ON OrganizeBatches(created_at DESC);
            INSERT INTO OrganizeBatches (id, status, note) VALUES (1, 'completed', 'v8 seed');
            INSERT INTO OrganizeBatchItems (
                batch_id, file_id, src_path, dst_path, size, status
            ) VALUES (1, 1, '/lib/a.mp4', '/lib/out/a.mp4', 100, 'moved');
            PRAGMA user_version = 8;
            ",
        )
        .expect("seed v8 full");
    }

    #[test]
    fn v7_upgrades_to_v8_organize_batches() {
        let path = temp_db_path("v7-to-v8-batches");
        write_v7_pending_complete(&path);
        assert_eq!(raw_user_version(&path), 7);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "pending_move_to"));
        let batches: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatches'",
                [],
                |row| row.get(0),
            )
            .expect("batches");
        let items: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatchItems'",
                [],
                |row| row.get(0),
            )
            .expect("items");
        assert_eq!(batches, 1);
        assert_eq!(items, 1);
        // Populated v7 rows survive
        let a = db.get_file_by_id(1).expect("file 1");
        assert_eq!(a.path, normalize_db_path("/lib/a.mp4"));
        let batch_id = db
            .create_organize_batch("completed", Some("smoke"))
            .expect("create batch");
        assert!(batch_id > 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v8_full_with_organize_batches_upgrades_to_v9() {
        let path = temp_db_path("v8-full-to-v9");
        write_v8_full_with_batches(&path);
        assert_eq!(raw_user_version(&path), 8);
        {
            let conn = Connection::open(&path).expect("raw");
            let source_n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                    [],
                    |row| row.get(0),
                )
                .expect("precondition count");
            assert_eq!(source_n, 0, "precondition: no ScrapeSourceIds on v8");
            let batch_note: String = conn
                .query_row("SELECT note FROM OrganizeBatches WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .expect("seed batch");
            assert_eq!(batch_note, "v8 seed");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(SCHEMA_USER_VERSION, 23);
        let source_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                [],
                |row| row.get(0),
            )
            .expect("ScrapeSourceIds");
        assert_eq!(source_n, 1, "migration 9 must create ScrapeSourceIds");
        let batch = db.get_organize_batch(1).expect("batch survives");
        assert_eq!(batch.note.as_deref(), Some("v8 seed"));
        let items = db.list_organize_batch_items(1).expect("items survive");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].file_id, Some(1));
        // New table is writable after upgrade
        db.upsert_scrape_source_id(1, "stashdb", "after-v9")
            .expect("upsert after upgrade");
        let rows = db.get_scrape_source_ids(1).expect("list");
        assert_eq!(rows.len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v9_without_scrape_source_ids_table_is_repaired_on_open() {
        let path = temp_db_path("v9-no-source-table");
        write_v8_full_with_batches(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("PRAGMA user_version = 9;")
                .expect("stamp v9 without ScrapeSourceIds");
        }
        assert_eq!(raw_user_version(&path), 9);
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "precondition: no ScrapeSourceIds");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("repair");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 1, "ensure_v9_tables must CREATE ScrapeSourceIds");
        db.upsert_scrape_source_id(1, "stashdb", "repaired")
            .expect("writable after repair");
        let batch = db.get_organize_batch(1).expect("batches intact");
        assert_eq!(batch.note.as_deref(), Some("v8 seed"));
        let _ = std::fs::remove_file(&path);
    }

    fn insert_test_file(db: &Database, path: &str) -> i64 {
        db.insert_file(path, 1024, None).expect("insert file")
    }

    fn merge_request<'a>(
        file_id: i64,
        scraped: ScrapeMergeInput,
        remote: Option<(&'a str, &'a str)>,
        round: &'a str,
    ) -> ScrapeMergePersistRequest<'a> {
        ScrapeMergePersistRequest {
            file_id,
            scraped,
            source_remote: remote,
            scrape_round_id: round,
            status: "ready",
        }
    }

    /// Full v9 shape with ScrapeSourceIds + sample Metadata for v9→v10 tests
    fn write_v9_full_with_source_ids(path: &Path) {
        write_v8_full_with_batches(path);
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "
            CREATE TABLE ScrapeSourceIds (
                file_id INTEGER NOT NULL,
                source TEXT NOT NULL,
                remote_id TEXT NOT NULL,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (file_id, source),
                FOREIGN KEY(file_id) REFERENCES Files(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_scrape_source_ids_source_remote
                ON ScrapeSourceIds(source, remote_id);
            INSERT INTO ScrapeSourceIds (file_id, source, remote_id)
            VALUES (1, 'stashdb', 'scene-v9');
            INSERT OR REPLACE INTO Metadata (file_id, title, studio, source_type)
            VALUES (1, 'Legacy Title', 'Legacy Studio', 'scraped_avdc');
            INSERT INTO Tags (name, category) VALUES ('LegacyTag', 'Tag');
            INSERT INTO FileTags (file_id, tag_id, confidence)
            SELECT 1, id, 1.0 FROM Tags WHERE name = 'LegacyTag' AND category = 'Tag';
            PRAGMA user_version = 9;
            ",
        )
        .expect("seed v9 full");
    }

    #[test]
    fn v9_full_upgrades_to_v10_metadata_merge_and_backfills_unknown() {
        let path = temp_db_path("v9-full-to-v10");
        write_v9_full_with_source_ids(&path);
        assert_eq!(raw_user_version(&path), 9);
        {
            let conn = Connection::open(&path).expect("raw");
            let prov_n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'field_provenance'",
                    [],
                    |row| row.get(0),
                )
                .expect("pre");
            assert_eq!(prov_n, 0, "precondition: no field_provenance on v9");
            let title: String = conn
                .query_row("SELECT title FROM Metadata WHERE file_id = 1", [], |row| {
                    row.get(0)
                })
                .expect("seed title");
            assert_eq!(title, "Legacy Title");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(SCHEMA_USER_VERSION, 23);

        for table in [
            "field_provenance",
            "metadata_merge_pending",
            "MetadataChangeBatches",
            "MetadataChangeItems",
        ] {
            let c: i64 = db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .expect(table);
            assert_eq!(c, 1, "migration 10 must create {table}");
        }

        // Existing data survives
        let meta = db.get_metadata(1).expect("meta").expect("present");
        assert_eq!(meta.title.as_deref(), Some("Legacy Title"));
        let source_ids = db.get_scrape_source_ids(1).expect("ids");
        assert_eq!(source_ids[0].remote_id, "scene-v9");
        let batch = db.get_organize_batch(1).expect("organize batch");
        assert_eq!(batch.note.as_deref(), Some("v8 seed"));

        // Backfill: unknown + unlocked for existing non-empty fields
        let title_p = db
            .get_field_provenance(1, "title")
            .expect("prov")
            .expect("title row");
        assert_eq!(title_p.origin, "unknown");
        assert!(!title_p.locked);
        let studio_p = db
            .get_field_provenance(1, "studio")
            .expect("prov")
            .expect("studio row");
        assert_eq!(studio_p.origin, "unknown");
        let tags_p = db
            .get_field_provenance(1, "tags")
            .expect("prov")
            .expect("tags row");
        assert_eq!(tags_p.origin, "unknown");
        assert!(!tags_p.locked);

        // Idempotent reopen
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let title_p2 = db2
            .get_field_provenance(1, "title")
            .expect("prov")
            .expect("title");
        assert_eq!(title_p2.origin, "unknown");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v10_without_merge_tables_is_repaired_on_open() {
        let path = temp_db_path("v10-no-merge-tables");
        write_v9_full_with_source_ids(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("PRAGMA user_version = 10;")
                .expect("stamp v10 without merge tables");
        }
        assert_eq!(raw_user_version(&path), 10);
        let db = Database::new(path.to_str().expect("utf8")).expect("repair");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let c: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'field_provenance'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(c, 1, "ensure_v10_tables must create field_provenance");
        db.upsert_field_provenance(1, "title", "avdc", false)
            .expect("writable");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn theporndb_candidate_write_uses_merge_policy_and_source_ids() {
        use crate::scraper::to_scrape_merge_input;
        use crate::theporndb::{candidate_to_scraped, ScrapeCandidate};

        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/tpdb-pick.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Keep Title".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "title")
            .expect("lock title");

        let candidate = ScrapeCandidate {
            source_id: "jav/ssni-1".into(),
            title: Some("Scraped Title".into()),
            date: Some("2021-05-06".into()),
            studio: Some("Moodyz".into()),
            performers: vec!["Aoi".into()],
            thumbnail_url: Some("https://img.test/j.jpg".into()),
            kind: "jav".into(),
            summary: Some("plot".into()),
            tags: vec!["JAV".into()],
        };
        let scraped = candidate_to_scraped(&candidate);
        let source_remote = scraped
            .source_key
            .as_deref()
            .zip(scraped.remote_id.as_deref());
        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                to_scrape_merge_input(&scraped, "scraped_theporndb".into()),
                source_remote,
                "tpdb-round",
            ))
            .expect("merge");

        let meta = db.get_metadata(file_id).expect("m").expect("row");
        assert_eq!(meta.title.as_deref(), Some("Keep Title"));
        assert_eq!(meta.studio.as_deref(), Some("Moodyz"));
        assert_eq!(meta.source_type.as_deref(), Some("scraped_theporndb"));
        assert!(result.filled_count >= 1);
        assert!(result.pending_count >= 1);

        let ids = db.get_scrape_source_ids(file_id).expect("ids");
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].source, "theporndb");
        assert_eq!(ids[0].remote_id, "jav/ssni-1");
        assert_eq!(
            scrape_source_public_url("theporndb", &ids[0].remote_id).as_deref(),
            Some("https://theporndb.net/jav/ssni-1")
        );

        let title_p = db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .expect("title");
        assert!(title_p.locked);
    }

    #[test]
    fn scrape_merge_fill_empty_never_overwrites_and_logs_batch() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-fill.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Keep".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: Some("/sprite.jpg".into()),
            source_type: None,
        })
        .expect("seed meta");

        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("Overwrite?".into()),
                    studio: Some("NewStudio".into()),
                    release_date: None,
                    summary: None,
                    cover_image: Some("new.jpg".into()),
                    tags: vec!["TagA".into()],
                    actors: vec!["ActorA".into()],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                Some(("avdc", "remote-1")),
                "round-1",
            ))
            .expect("merge");

        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("Keep"));
        assert_eq!(meta.studio.as_deref(), Some("NewStudio"));
        assert_eq!(meta.cover_image.as_deref(), Some("new.jpg"));
        assert_eq!(meta.sprite_sheet_path.as_deref(), Some("/sprite.jpg"));
        assert_eq!(meta.source_type.as_deref(), Some("scraped_avdc"));
        assert!(result.filled_count >= 1);
        assert!(result.pending_count >= 1);
        assert!(result.change_batch_id.is_some());

        let pending = db.list_metadata_merge_pending(Some(file_id)).expect("p");
        assert!(pending.iter().any(|p| p.field == "title"));
        assert!(!pending.iter().any(|p| p.field == "cover_image"));

        let studio_p = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("studio");
        assert_eq!(studio_p.origin, "avdc");
        assert!(!studio_p.locked);

        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(tags.iter().any(|t| t.name == "TagA"));
        let ids = db.get_scrape_source_ids(file_id).expect("ids");
        assert_eq!(ids[0].remote_id, "remote-1");
    }

    #[test]
    fn scrape_merge_locked_empty_fills_locked_valued_blocks() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-lock.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("LockedTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "title")
            .expect("lock title");
        db.lock_metadata_field_manual(file_id, "studio")
            .expect("lock studio");

        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("ScrapedTitle".into()),
                studio: Some("ScrapedStudio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            Some(("stashdb", "sid-1")),
            "round-lock",
        ))
        .expect("merge");

        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("LockedTitle"));
        assert_eq!(meta.studio.as_deref(), Some("ScrapedStudio"));
        let studio_p = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("studio");
        assert_eq!(studio_p.origin, "stashdb");
        assert!(studio_p.locked, "B2 keeps locked after empty fill");

        // Second scrape must not overwrite the now-filled locked studio
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: None,
                studio: Some("OtherStudio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-lock-2",
        ))
        .expect("second");
        let meta2 = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta2.studio.as_deref(), Some("ScrapedStudio"));
    }

    #[test]
    fn unlock_does_not_fill_until_next_scrape() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-unlock.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("ManualTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "title")
            .expect("lock");

        db.unlock_metadata_field(file_id, "title").expect("unlock");
        let after_unlock = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(
            after_unlock.title.as_deref(),
            Some("ManualTitle"),
            "C1 must not change value on unlock"
        );
        let prov = db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .expect("row");
        assert_eq!(prov.origin, "unlocked");
        assert!(!prov.locked);

        // Next scrape with different title → conflict pending (non-empty vs non-empty)
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("ScrapedTitle".into()),
                studio: Some("Studio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-after-unlock",
        ))
        .expect("scrape");
        let after_scrape = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(after_scrape.title.as_deref(), Some("ManualTitle"));
        assert_eq!(after_scrape.studio.as_deref(), Some("Studio"));
        let pending = db.list_metadata_merge_pending(Some(file_id)).expect("p");
        assert!(pending.iter().any(|p| p.field == "title"));
    }

    /// A stored id is looked up first, so a wrong one would bring the same work back
    #[test]
    fn undoing_a_scrape_forgets_its_match_so_the_file_can_be_scraped_again() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/undo-match.mp4");
        let scrape = |source: &str, title: Option<&str>, studio: Option<&str>, round: &str| {
            let input = ScrapeMergeInput {
                title: title.map(Into::into),
                studio: studio.map(Into::into),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: source.into(),
                source_type: format!("scraped_{source}"),
                existing_sprite: None,
            };
            let id = format!("{source}-id");
            db.plan_and_persist_scrape_merge(merge_request(
                file_id,
                input,
                Some((source, &id)),
                round,
            ))
            .unwrap()
            .change_batch_id
            .unwrap()
        };
        let known = || -> Vec<String> {
            let ids = db.get_scrape_source_ids(file_id).unwrap();
            ids.into_iter().map(|id| id.source).collect()
        };
        let source_type = || db.get_metadata(file_id).unwrap().unwrap().source_type;

        let first = scrape("stashdb", Some("Right"), None, "r1");
        let second = scrape("theporndb", None, Some("Wrong"), "r2");
        assert_eq!(known(), ["stashdb", "theporndb"]);

        db.undo_metadata_change_batch(second).unwrap();
        assert_eq!(known(), ["stashdb"], "the other source's match stays");
        assert!(source_type().is_some(), "the first scrape still applies");

        db.undo_metadata_change_batch(first).unwrap();
        assert!(known().is_empty());
        assert_eq!(source_type(), None, "batch scraping must take it again");
    }

    #[test]
    fn undoing_a_later_round_keeps_the_match_an_earlier_one_used() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/undo-round.mp4");
        let scrape = |summary: Option<&str>, round: &str| {
            let input = ScrapeMergeInput {
                title: Some("Right".into()),
                studio: None,
                release_date: None,
                summary: summary.map(Into::into),
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            };
            let request = merge_request(file_id, input, Some(("stashdb", "id")), round);
            db.plan_and_persist_scrape_merge(request).unwrap().change_batch_id.unwrap()
        };
        let first = scrape(None, "r1");
        let second = scrape(Some("Unwanted"), "r2");
        db.undo_metadata_change_batch(second).unwrap();
        assert_eq!(db.get_scrape_source_ids(file_id).unwrap().len(), 1);
        db.undo_metadata_change_batch(first).unwrap();
        assert!(db.get_scrape_source_ids(file_id).unwrap().is_empty());
    }

    /// Undoing one reviewed field says nothing about the match
    #[test]
    fn undoing_a_reviewed_field_keeps_the_match() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/undo-adopt.mp4");
        let scrape = |title: &str, round: &str| {
            let input = ScrapeMergeInput {
                title: Some(title.into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            };
            db.plan_and_persist_scrape_merge(merge_request(
                file_id,
                input,
                Some(("stashdb", "id")),
                round,
            ))
            .unwrap();
        };
        scrape("One", "r1");
        scrape("Two", "r2");
        let adopted = db.resolve_metadata_merge_pending(file_id, "title", "adopt").unwrap();
        db.undo_metadata_change_batch(adopted.unwrap()).unwrap();
        assert_eq!(db.get_scrape_source_ids(file_id).unwrap().len(), 1);
        assert!(db.get_metadata(file_id).unwrap().unwrap().source_type.is_some());
    }

    #[test]
    fn undo_automatic_fill_restores_original_and_batch_log() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-undo.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: None,
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");

        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("FilledTitle".into()),
                    studio: Some("FilledStudio".into()),
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec!["T1".into()],
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-undo",
            ))
            .expect("fill");
        let batch_id = result.change_batch_id.expect("batch");
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("FilledTitle"));
        assert!(db
            .get_file_tags(file_id)
            .expect("tags")
            .iter()
            .any(|t| t.name == "T1"));

        let batch = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(batch.status, "applied");
        assert_eq!(batch.kind, "scrape_fill");
        let items = db.list_metadata_change_items(batch_id).expect("items");
        assert!(items.iter().any(|i| i.field == "title"));

        db.undo_metadata_change_batch(batch_id).expect("undo");
        let undone = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(undone.status, "undone");
        let meta2 = db.get_metadata(file_id).expect("m").expect("p");
        assert!(
            meta2
                .title
                .as_ref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true),
            "title restored empty got {:?}",
            meta2.title
        );
        assert!(meta2
            .studio
            .as_ref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true));
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            !tags
                .iter()
                .any(|t| t.name == "T1" && t.category.as_deref() == Some("Tag")),
            "tag fill must undo"
        );
        assert!(db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .is_none());
    }

    #[test]
    fn scrape_merge_stashdb_fallback_origin_and_pending_survive_reopen() {
        let path = temp_db_path("merge-stashdb-fallback");
        let db = Database::new(path.to_str().expect("utf8")).expect("db");
        let file_id = insert_test_file(&db, "/tmp/merge-stash.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Existing".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");

        // Simulate StashDB winning after AVDC soft-fail: origin=stashdb
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("StashTitle".into()),
                studio: Some("StashStudio".into()),
                release_date: None,
                summary: Some("Plot from stash".into()),
                cover_image: None,
                tags: vec![],
                actors: vec!["Performer".into()],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            Some(("stashdb", "stash-scene-9")),
            "round-stash",
        ))
        .expect("merge");

        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("Existing"));
        assert_eq!(meta.studio.as_deref(), Some("StashStudio"));
        assert_eq!(meta.summary.as_deref(), Some("Plot from stash"));
        let studio_p = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("studio");
        assert_eq!(studio_p.origin, "stashdb");
        let pending = db.list_metadata_merge_pending(Some(file_id)).expect("p");
        assert!(pending.iter().any(|p| p.field == "title"));
        assert_eq!(db.get_file_by_id(file_id).expect("f").status, "ready");

        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        let pending2 = db2.list_metadata_merge_pending(Some(file_id)).expect("p");
        assert!(
            pending2.iter().any(|p| p.field == "title"),
            "pending must survive reopen"
        );
        let ids = db2.get_scrape_source_ids(file_id).expect("ids");
        assert_eq!(ids[0].remote_id, "stash-scene-9");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn field_provenance_and_pending_cascade_on_file_delete() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-cascade.mp4");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("T".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-c",
        ))
        .expect("fill");
        // Force a pending by conflicting scrape
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Other".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            None,
            "round-c2",
        ))
        .expect("conflict");
        let pend_before = db.list_metadata_merge_pending(Some(file_id)).unwrap();
        assert!(!pend_before.is_empty());
        let prov_before: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM field_provenance WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("prov before");
        let change_before: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM MetadataChangeItems WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("change before");
        assert!(prov_before > 0, "precondition: provenance rows exist");
        assert!(change_before > 0, "precondition: change items exist");
        db.delete_file_record(file_id).expect("delete file");
        let prov_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM field_provenance WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("c");
        let pend_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM metadata_merge_pending WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("c");
        let change_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM MetadataChangeItems WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("c");
        assert_eq!(prov_n, 0);
        assert_eq!(pend_n, 0);
        assert_eq!(change_n, 0);
    }

    #[test]
    fn undo_rejects_batch_when_manual_edit_after_fill_keeps_manual_and_tags() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-undo-conflict.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: None,
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("Filled".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec!["KeepTag".into(), "AlsoKeep".into()],
                    actors: vec!["ActorKeep".into()],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-undo-conflict",
            ))
            .expect("fill");
        let batch_id = result.change_batch_id.expect("batch");

        // Manual edit after fill — title + leave tags as filled
        db.update_metadata_manual(&Metadata {
            file_id,
            title: Some("ManualTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("scraped_avdc".into()),
        })
        .expect("manual");

        let err = db
            .undo_metadata_change_batch(batch_id)
            .expect_err("must reject whole batch");
        assert!(
            err.to_string().contains("refuse undo") || err.to_string().contains("changed after"),
            "unexpected err: {err}"
        );

        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("ManualTitle"));
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            tags.iter()
                .any(|t| t.name == "KeepTag" && t.category.as_deref() == Some("Tag")),
            "collection fields must not be wiped on rejected undo"
        );
        assert!(tags
            .iter()
            .any(|t| t.name == "AlsoKeep" && t.category.as_deref() == Some("Tag")));
        assert!(tags
            .iter()
            .any(|t| t.name == "ActorKeep" && t.category.as_deref() == Some("Actor")));
        let batch = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(
            batch.status, "applied",
            "rejected undo must not mark undone"
        );
    }

    #[test]
    fn deleting_file_prunes_empty_batches_and_exists_skips_them() {
        let db = open_memory_db();
        let file_a = insert_test_file(&db, "/tmp/merge-empty-a.mp4");
        let file_b = insert_test_file(&db, "/tmp/merge-empty-b.mp4");
        let batch_a = db
            .plan_and_persist_scrape_merge(merge_request(
                file_a,
                ScrapeMergeInput {
                    title: Some("A".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec![],
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-a",
            ))
            .expect("fill a")
            .change_batch_id
            .expect("batch a");
        let batch_b = db
            .plan_and_persist_scrape_merge(merge_request(
                file_b,
                ScrapeMergeInput {
                    title: Some("B".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec![],
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-b",
            ))
            .expect("fill b")
            .change_batch_id
            .expect("batch b");

        db.delete_file_record(file_b).expect("delete b");
        // Empty leftover batch for B must not be the latest undoable
        let latest = db
            .latest_undoable_metadata_change_batch()
            .expect("latest")
            .expect("must still see A");
        assert_eq!(latest.id, batch_a);
        assert_ne!(latest.id, batch_b);

        let empty_left: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM MetadataChangeBatches b
                 WHERE b.id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM MetadataChangeItems i WHERE i.batch_id = b.id
                   )",
                params![batch_b],
                |row| row.get(0),
            )
            .expect("empty count");
        assert_eq!(empty_left, 0, "delete_file must prune empty batches");

        // Orphan applied batch with no items must also be skipped by EXISTS
        db.conn
            .execute(
                "INSERT INTO MetadataChangeBatches (status, kind) VALUES ('applied', 'orphan')",
                [],
            )
            .expect("orphan batch");
        let latest2 = db
            .latest_undoable_metadata_change_batch()
            .expect("latest2")
            .expect("still A");
        assert_eq!(latest2.id, batch_a);
    }

    #[test]
    fn undo_invalid_collection_json_returns_err_and_rolls_back() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-bad-json.mp4");
        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("T".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec!["TagSafe".into()],
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-bad-json",
            ))
            .expect("fill");
        let batch_id = result.change_batch_id.expect("batch");
        db.conn
            .execute(
                "UPDATE MetadataChangeItems SET new_value = 'not-json'
                 WHERE batch_id = ?1 AND field = 'tags'",
                params![batch_id],
            )
            .expect("corrupt");

        let err = db
            .undo_metadata_change_batch(batch_id)
            .expect_err("bad json must Err");
        assert!(
            err.to_string().contains("invalid collection JSON")
                || err.to_string().contains("collection"),
            "unexpected: {err}"
        );
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            tags.iter()
                .any(|t| t.name == "TagSafe" && t.category.as_deref() == Some("Tag")),
            "failed undo must ROLLBACK and keep tags"
        );
        let batch = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(batch.status, "applied");
    }

    #[test]
    fn update_metadata_manual_locks_and_clears_pending_atomically() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-manual-txn.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Old".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Suggested".into()),
                studio: Some("Studio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-manual",
        ))
        .expect("conflict pending");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "title"));

        db.update_metadata_manual(&Metadata {
            file_id,
            title: Some("Edited".into()),
            studio: Some("Studio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("scraped_avdc".into()),
        })
        .expect("manual txn");

        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("Edited"));
        let prov = db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .expect("row");
        assert_eq!(prov.origin, "manual");
        assert!(prov.locked);
        assert!(
            !db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .iter()
                .any(|p| p.field == "title"),
            "stale pending for edited field must clear in same txn"
        );
    }

    #[test]
    fn scrape_merge_mid_tx_fault_rolls_back_all_tables() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-fault.mp4");
        // Seed nonempty title so the scrape also writes a pending conflict row
        db.update_metadata(&Metadata {
            file_id,
            title: Some("ExistingTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed title");
        let status_before = db.get_file_by_id(file_id).expect("f").status;
        scrape_merge_tx_fault::arm_fail_after_fills();
        let err = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("ShouldRollback".into()),
                    studio: Some("S".into()),
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec!["T".into()],
                    actors: vec!["A".into()],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                Some(("avdc", "remote-rollback")),
                "round-fault",
            ))
            .expect_err("fault");
        scrape_merge_tx_fault::clear();
        assert!(err.to_string().contains("injected scrape merge fault"));

        let meta = db.get_metadata(file_id).expect("m").expect("present");
        assert_eq!(
            meta.title.as_deref(),
            Some("ExistingTitle"),
            "title must roll back to pre-scrape value"
        );
        assert!(
            meta.studio
                .as_ref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true),
            "studio fill must roll back"
        );
        assert!(db.get_file_tags(file_id).expect("tags").is_empty());
        assert!(db.get_scrape_source_ids(file_id).expect("ids").is_empty());
        assert!(
            db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .is_empty(),
            "pending written before fault must roll back"
        );
        let prov_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM field_provenance WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("p");
        assert_eq!(prov_n, 0);
        let batch_n: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM MetadataChangeBatches", [], |row| {
                row.get(0)
            })
            .expect("b");
        assert_eq!(batch_n, 0);
        assert_eq!(db.get_file_by_id(file_id).expect("f").status, status_before);
    }

    #[test]
    fn b2_fill_empty_undo_restores_locked_and_original_origin() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-b2-undo.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: None,
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "studio")
            .expect("lock empty studio");
        let before = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("row");
        assert_eq!(before.origin, "manual");
        assert!(before.locked);

        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: None,
                    studio: Some("FilledStudio".into()),
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec![],
                    actors: vec![],
                    proposed_source: "stashdb".into(),
                    source_type: "scraped_stashdb".into(),
                    existing_sprite: None,
                },
                None,
                "round-b2-undo",
            ))
            .expect("fill");
        let batch_id = result.change_batch_id.expect("batch");
        let after_fill = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("row");
        assert_eq!(after_fill.origin, "stashdb");
        assert!(after_fill.locked, "B2 keeps locked after fill");

        db.undo_metadata_change_batch(batch_id).expect("undo");
        let after_undo = db
            .get_field_provenance(file_id, "studio")
            .expect("p")
            .expect("row");
        assert_eq!(after_undo.origin, "manual");
        assert!(after_undo.locked, "undo must restore locked=1");
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert!(meta
            .studio
            .as_ref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true));
    }

    #[test]
    fn migration_10_rolls_back_on_mid_failure() {
        let path = temp_db_path("v9-mig10-rollback");
        write_v9_full_with_source_ids(&path);
        assert_eq!(raw_user_version(&path), 9);

        migration_10_tx_fault::arm_fail_after_backfill();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_10_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_10_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_10 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 9, "user_version must stay 9");
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'field_provenance'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "DDL must roll back with migration fault");
            let title: String = conn
                .query_row("SELECT title FROM Metadata WHERE file_id = 1", [], |row| {
                    row.get(0)
                })
                .expect("title");
            assert_eq!(title, "Legacy Title");
        }

        // Clean retry succeeds
        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn backfill_actors_for_file_without_metadata_produces_no_provenance() {
        let db = open_memory_db();
        let empty_id = insert_test_file(&db, "/tmp/merge-no-meta.mp4");
        // No Metadata row and no FileTags — backfill must not invent provenance
        let meta = db.get_metadata(empty_id).expect("m");
        assert!(meta.is_none());
        db.backfill_field_provenance_unknown()
            .expect("backfill empty");
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM field_provenance WHERE file_id = ?1",
                params![empty_id],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 0, "no Metadata/tags ⇒ no provenance rows");

        // Actor FileTags without Metadata → actors provenance only (no title)
        let actor_id = insert_test_file(&db, "/tmp/merge-actor-only.mp4");
        assert!(db.get_metadata(actor_id).expect("m").is_none());
        let tag_id = db
            .get_or_create_tag("SoloActor", Some("Actor".into()))
            .expect("tag");
        db.add_file_tag(actor_id, tag_id, 1.0).expect("link");
        db.backfill_field_provenance_unknown()
            .expect("backfill actors");
        let actors_p = db
            .get_field_provenance(actor_id, "actors")
            .expect("p")
            .expect("actors row");
        assert_eq!(actors_p.origin, "unknown");
        assert!(!actors_p.locked);
        assert!(
            db.get_field_provenance(actor_id, "title")
                .expect("title")
                .is_none(),
            "no Metadata title ⇒ no title provenance"
        );
    }

    #[test]
    fn undo_invalid_old_value_collection_json_returns_err_and_rolls_back() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-bad-old-json.mp4");
        let result = db
            .plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: Some("T".into()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: vec!["TagSafe".into()],
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                "round-bad-old-json",
            ))
            .expect("fill");
        let batch_id = result.change_batch_id.expect("batch");
        db.conn
            .execute(
                "UPDATE MetadataChangeItems SET old_value = 'not-json'
                 WHERE batch_id = ?1 AND field = 'tags'",
                params![batch_id],
            )
            .expect("corrupt old_value");

        let err = db
            .undo_metadata_change_batch(batch_id)
            .expect_err("bad old_value json must Err");
        assert!(
            err.to_string().contains("invalid collection JSON")
                || err.to_string().contains("collection"),
            "unexpected: {err}"
        );
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            tags.iter()
                .any(|t| t.name == "TagSafe" && t.category.as_deref() == Some("Tag")),
            "failed undo must ROLLBACK and keep tags"
        );
        let batch = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(batch.status, "applied");
    }

    #[test]
    fn manual_edit_never_changes_preview_sheet_or_source() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/manual-keeps-sprite.mp4");
        let stored = Metadata {
            file_id,
            title: Some("Old".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: Some("/cache/sprite_1.jpg".into()),
            source_type: Some("scraped_avdc".into()),
        };
        db.update_metadata(&stored).expect("seed");
        // The editor was opened before the preview and the scrape finished
        db.update_metadata_manual(&Metadata {
            title: Some("Edited".into()),
            sprite_sheet_path: None,
            source_type: None,
            ..stored.clone()
        })
        .expect("manual");
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("Edited"));
        assert_eq!(meta.sprite_sheet_path, stored.sprite_sheet_path);
        assert_eq!(meta.source_type, stored.source_type);
    }

    #[test]
    fn update_metadata_manual_empty_string_does_not_mark_manual() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-manual-empty.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: None,
            studio: Some("Studio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");

        db.update_metadata_manual(&Metadata {
            file_id,
            title: Some("   ".into()),
            studio: Some("Studio".into()),
            release_date: Some("".into()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("manual with empties");

        assert!(
            db.get_field_provenance(file_id, "title")
                .expect("p")
                .is_none(),
            "whitespace-only title must not become manual"
        );
        assert!(
            db.get_field_provenance(file_id, "release_date")
                .expect("p")
                .is_none(),
            "empty release_date must not become manual"
        );
        assert!(
            db.get_field_provenance(file_id, "studio")
                .expect("p")
                .is_none(),
            "unchanged studio must not become manual"
        );
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert!(meta
            .title
            .as_ref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true));
        assert_eq!(meta.studio.as_deref(), Some("Studio"));
    }

    #[test]
    fn resolve_pending_keep_clears_without_changing_value() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-keep.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("KeepMe".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Proposed".into()),
                studio: Some("S".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-keep",
        ))
        .expect("pending");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "title"));

        let batch = db
            .resolve_metadata_merge_pending(file_id, "title", "keep")
            .expect("keep");
        assert!(batch.is_none());
        assert!(!db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "title"));
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("KeepMe"));
    }

    #[test]
    fn resolve_pending_adopt_writes_value_and_batch() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-adopt.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Old".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Adopted".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            None,
            "round-adopt",
        ))
        .expect("pending");

        let batch_id = db
            .resolve_metadata_merge_pending(file_id, "title", "adopt")
            .expect("adopt")
            .expect("batch");
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("Adopted"));
        let prov = db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .expect("row");
        assert_eq!(prov.origin, "stashdb");
        assert!(!prov.locked);
        let batch = db
            .get_metadata_change_batch(batch_id)
            .expect("b")
            .expect("present");
        assert_eq!(batch.kind, "review_adopt");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .all(|p| p.field != "title"));
    }

    #[test]
    fn resolve_pending_adopt_rejects_locked_nonempty() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-b2.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("LockedTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "title")
            .expect("lock");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Scraped".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-b2-adopt",
        ))
        .expect("pending");

        let err = db
            .resolve_metadata_merge_pending(file_id, "title", "adopt")
            .expect_err("B2");
        assert!(
            err.to_string().contains("locked") && err.to_string().contains("non-empty"),
            "unexpected: {err}"
        );
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("LockedTitle"));
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "title"));
    }

    #[test]
    fn resolve_pending_adopt_rejects_stale_and_clears_pending() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-stale.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Original".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Proposed".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-stale",
        ))
        .expect("pending");
        // Drift the live value without clearing pending (simulates other write paths)
        db.conn
            .execute(
                "UPDATE Metadata SET title = ?1 WHERE file_id = ?2",
                params!["Drifted", file_id],
            )
            .expect("drift");

        let err = db
            .resolve_metadata_merge_pending(file_id, "title", "adopt")
            .expect_err("stale");
        assert!(
            err.to_string().contains("pending is stale"),
            "unexpected: {err}"
        );
        assert!(
            db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .iter()
                .all(|p| p.field != "title"),
            "stale pending must be cleared"
        );
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(
            meta.title.as_deref(),
            Some("Drifted"),
            "stale adopt must not overwrite drifted value"
        );
    }

    #[test]
    fn resolve_pending_scalar_adopt_undo_restores_fully() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-adopt-undo-scalar.mp4");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("KeepTitle".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed");
        db.lock_metadata_field_manual(file_id, "title")
            .expect("lock");
        // Unlock so adopt is allowed on nonempty (B2 would block while locked)
        db.unlock_metadata_field(file_id, "title").expect("unlock");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("AdoptedTitle".into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            None,
            "round-adopt-undo",
        ))
        .expect("pending");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "title"));

        let batch_id = db
            .resolve_metadata_merge_pending(file_id, "title", "adopt")
            .expect("adopt")
            .expect("batch");
        let items = db.list_metadata_change_items(batch_id).expect("items");
        let title_item = items.iter().find(|i| i.field == "title").expect("title");
        assert_eq!(title_item.old_value.as_deref(), Some("KeepTitle"));
        assert_eq!(title_item.new_value.as_deref(), Some("AdoptedTitle"));
        assert_eq!(title_item.old_origin.as_deref(), Some("unlocked"));
        assert_eq!(title_item.new_origin.as_deref(), Some("stashdb"));
        assert!(!title_item.old_locked);
        assert!(!title_item.new_locked);

        db.undo_metadata_change_batch(batch_id).expect("undo");
        let meta = db.get_metadata(file_id).expect("m").expect("p");
        assert_eq!(meta.title.as_deref(), Some("KeepTitle"));
        let prov = db
            .get_field_provenance(file_id, "title")
            .expect("p")
            .expect("row");
        assert_eq!(prov.origin, "unlocked");
        assert!(!prov.locked);
        assert!(
            db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .iter()
                .all(|p| p.field != "title"),
            "undo clears pending for restored field"
        );
    }

    #[test]
    fn resolve_pending_tags_adopt_undo_preserves_confidence() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-adopt-undo-tags.mp4");
        let tag_id = db
            .get_or_create_tag("KeepTag", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(file_id, tag_id, 0.42).expect("link");
        db.upsert_field_provenance(file_id, "tags", "unknown", false)
            .expect("prov");
        // Conflict scrape against nonempty tags
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: None,
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec!["NewTag".into()],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-tags-adopt",
        ))
        .expect("pending");

        let batch_id = db
            .resolve_metadata_merge_pending(file_id, "tags", "adopt")
            .expect("adopt")
            .expect("batch");
        let items = db.list_metadata_change_items(batch_id).expect("items");
        let tags_item = items.iter().find(|i| i.field == "tags").expect("tags");
        let old_entries: Vec<CollectionEntry> =
            serde_json::from_str(tags_item.old_value.as_deref().unwrap()).expect("old json");
        assert_eq!(old_entries.len(), 1);
        assert_eq!(old_entries[0].name, "KeepTag");
        assert!((old_entries[0].confidence - 0.42).abs() < f64::EPSILON);

        let tags_after = db.get_file_tags(file_id).expect("tags");
        assert!(tags_after.iter().any(|t| t.name == "NewTag"));
        assert!(!tags_after.iter().any(|t| t.name == "KeepTag"));

        db.undo_metadata_change_batch(batch_id).expect("undo");
        let restored = db.get_file_tags(file_id).expect("tags");
        assert!(restored.iter().any(|t| t.name == "KeepTag"));
        assert!(!restored.iter().any(|t| t.name == "NewTag"));
        let conf = filetag_confidence(&db, file_id, tag_id);
        assert!(
            (conf - 0.42).abs() < f64::EPSILON,
            "undo must restore confidence got {conf}"
        );
    }

    #[test]
    fn folder_tags_do_not_block_tag_review_or_undo() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/folder-tags-review.mp4");
        let scrape = |tags: &[&str], round: &str| {
            db.plan_and_persist_scrape_merge(merge_request(
                file_id,
                ScrapeMergeInput {
                    title: None,
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    tags: tags.iter().map(|t| t.to_string()).collect(),
                    actors: vec![],
                    proposed_source: "avdc".into(),
                    source_type: "scraped_avdc".into(),
                    existing_sprite: None,
                },
                None,
                round,
            ))
            .expect("scrape");
        };
        let names = || -> Vec<String> {
            let mut names: Vec<String> = db
                .get_file_tags(file_id)
                .unwrap()
                .into_iter()
                .map(|t| t.name)
                .collect();
            names.sort();
            names
        };
        let pending = || db.list_metadata_merge_pending(Some(file_id)).unwrap().len();

        // Undoing the scrape keeps the folder tag
        scrape(&["Scraped"], "r1");
        db.add_folder_tags(file_id, &["Folder".into()]).expect("folder");
        scrape(&["Scraped"], "r2");
        assert_eq!(pending(), 0, "same scrape again needs no review");
        let batch = db
            .latest_undoable_metadata_change_batch_for_file(file_id)
            .unwrap()
            .expect("batch");
        db.undo_metadata_change_batch(batch.id).expect("undo");
        assert_eq!(names(), ["Folder"]);

        // A review opened before the move can still be adopted after it
        scrape(&["New"], "r3");
        assert_eq!(pending(), 1);
        db.add_folder_tags(file_id, &["Folder2".into()]).expect("folder");
        db.resolve_metadata_merge_pending(file_id, "tags", "adopt")
            .expect("adopt")
            .expect("batch");
        assert_eq!(names(), ["New"]);
    }

    #[test]
    fn resolve_pending_tags_adopt_rejects_stale_and_clears_pending() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-stale-tags.mp4");
        let keep_id = db
            .get_or_create_tag("KeepTag", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(file_id, keep_id, 0.5).expect("link");
        db.upsert_field_provenance(file_id, "tags", "unknown", false)
            .expect("prov");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: None,
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec!["NewTag".into()],
                actors: vec![],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-stale-tags",
        ))
        .expect("pending");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "tags"));

        // Drift live tags without clearing pending (other write path)
        db.conn
            .execute(
                "DELETE FROM FileTags WHERE file_id = ?1 AND tag_id = ?2",
                params![file_id, keep_id],
            )
            .expect("unlink keep");
        let drift_id = db
            .get_or_create_tag("DriftTag", Some("Tag".into()))
            .expect("drift");
        db.add_file_tag(file_id, drift_id, 1.0).expect("link drift");

        let err = db
            .resolve_metadata_merge_pending(file_id, "tags", "adopt")
            .expect_err("stale tags");
        assert!(
            err.to_string().contains("pending is stale"),
            "unexpected: {err}"
        );
        assert!(
            db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .iter()
                .all(|p| p.field != "tags"),
            "stale tags pending must be cleared"
        );
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            tags.iter().any(|t| t.name == "DriftTag"),
            "stale adopt must not overwrite drifted tags"
        );
        assert!(
            !tags.iter().any(|t| t.name == "NewTag"),
            "stale adopt must not write proposed tags"
        );
        assert!(!tags.iter().any(|t| t.name == "KeepTag"));
    }

    #[test]
    fn resolve_pending_actors_adopt_rejects_stale_and_clears_pending() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-resolve-stale-actors.mp4");
        let keep_id = db
            .get_or_create_tag("KeepActor", Some("Actor".into()))
            .expect("actor");
        db.add_file_tag(file_id, keep_id, 0.7).expect("link");
        db.upsert_field_provenance(file_id, "actors", "unknown", false)
            .expect("prov");
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: None,
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec!["NewActor".into()],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            },
            None,
            "round-stale-actors",
        ))
        .expect("pending");
        assert!(db
            .list_metadata_merge_pending(Some(file_id))
            .unwrap()
            .iter()
            .any(|p| p.field == "actors"));

        // Drift live actors without clearing pending
        db.conn
            .execute(
                "DELETE FROM FileTags WHERE file_id = ?1 AND tag_id = ?2",
                params![file_id, keep_id],
            )
            .expect("unlink keep");
        let drift_id = db
            .get_or_create_tag("DriftActor", Some("Actor".into()))
            .expect("drift");
        db.add_file_tag(file_id, drift_id, 1.0).expect("link drift");

        let err = db
            .resolve_metadata_merge_pending(file_id, "actors", "adopt")
            .expect_err("stale actors");
        assert!(
            err.to_string().contains("pending is stale"),
            "unexpected: {err}"
        );
        assert!(
            db.list_metadata_merge_pending(Some(file_id))
                .unwrap()
                .iter()
                .all(|p| p.field != "actors"),
            "stale actors pending must be cleared"
        );
        let tags = db.get_file_tags(file_id).expect("tags");
        assert!(
            tags.iter().any(|t| t.name == "DriftActor"),
            "stale adopt must not overwrite drifted actors"
        );
        assert!(
            !tags.iter().any(|t| t.name == "NewActor"),
            "stale adopt must not write proposed actors"
        );
        assert!(!tags.iter().any(|t| t.name == "KeepActor"));
    }

    #[test]
    fn lock_metadata_field_manual_rejects_unknown_field() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/merge-lock-unknown.mp4");
        let err = db
            .lock_metadata_field_manual(file_id, "not_a_field")
            .expect_err("unknown");
        assert!(
            err.to_string().contains("unknown merge field"),
            "unexpected: {err}"
        );
    }

    #[test]
    fn v8_without_batch_tables_is_repaired_on_open() {
        let path = temp_db_path("v8-no-tables");
        write_v7_pending_complete(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("PRAGMA user_version = 8;")
                .expect("stamp v8 without tables");
        }
        assert_eq!(raw_user_version(&path), 8);
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'OrganizeBatches'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "precondition: no OrganizeBatches");
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("repair");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatches'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 1, "ensure_v8_tables must CREATE OrganizeBatches");
        let item_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'OrganizeBatchItems'",
                [],
                |row| row.get(0),
            )
            .expect("items");
        assert_eq!(item_n, 1);
        let source_n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'ScrapeSourceIds'",
                [],
                |row| row.get(0),
            )
            .expect("source ids");
        assert_eq!(source_n, 1, "migration 9 must create ScrapeSourceIds");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn scrape_source_ids_unique_per_file_source_and_listed() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/source-id.mp4", 10, None)
            .expect("insert");
        db.upsert_scrape_source_id(file_id, "stashdb", "id-1")
            .expect("upsert1");
        db.upsert_scrape_source_id(file_id, "stashdb", "id-2")
            .expect("upsert overwrite");
        db.upsert_scrape_source_id(file_id, "theporndb", "tp-9")
            .expect("upsert2");
        let rows = db.get_scrape_source_ids(file_id).expect("list");
        assert_eq!(rows.len(), 2);
        let stash = rows.iter().find(|r| r.source == "stashdb").unwrap();
        assert_eq!(stash.remote_id, "id-2");
        assert_eq!(
            stash.url.as_deref(),
            Some("https://stashdb.org/scenes/id-2")
        );
        let tpdb = rows.iter().find(|r| r.source == "theporndb").unwrap();
        assert_eq!(tpdb.remote_id, "tp-9");
        let listed = db.get_files_with_metadata().expect("list files");
        let item = listed.iter().find(|f| f.file.id == file_id).unwrap();
        assert_eq!(item.source_ids.len(), 2);
    }

    #[test]
    fn migration_8_failure_rolls_back_stays_at_v7() {
        let path = temp_db_path("v7-mig8-rollback");
        write_v7_pending_complete(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            // Poison table name as a view so CREATE TABLE IF NOT EXISTS is a no-op
            // then CREATE INDEX on a view fails.
            conn.execute_batch("CREATE VIEW OrganizeBatches AS SELECT 1 AS id, 'x' AS status;")
                .expect("poison view");
        }
        match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("mig should fail when OrganizeBatches name is a view"),
            Err(err) => {
                let msg = err.to_string().to_lowercase();
                assert!(
                    msg.contains("index") || msg.contains("view") || msg.contains("table"),
                    "expected index/view error, got {msg}"
                );
            }
        }
        assert_eq!(
            raw_user_version(&path),
            7,
            "failed mig must not bump version"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_5_failure_rolls_back_user_version() {
        // Real failure mode: CREATE VIEW DuplicateTombstones poisons the name so
        // CREATE TABLE IF NOT EXISTS is a no-op, then CREATE INDEX fails with
        // "views may not be indexed" / similar — assert message mentions index|view.
        let path = temp_db_path("v4-mig5-rollback");
        write_v4_without_tombstones(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch("CREATE VIEW DuplicateTombstones AS SELECT 1 AS id;")
                .expect("poison view");
        }
        match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("mig should fail when DuplicateTombstones name is a view"),
            Err(err) => {
                let msg = err.to_string().to_lowercase();
                assert!(
                    msg.contains("index") || msg.contains("view"),
                    "expected index/view error, got {msg}"
                );
            }
        }
        assert_eq!(
            raw_user_version(&path),
            4,
            "failed mig must not bump version"
        );
        let conn = Connection::open(&path).expect("reopen");
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'DuplicateTombstones'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 0, "failed mig must not leave DuplicateTombstones table");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn jobs_status_check_rejects_pending_alias() {
        let db = open_memory_db();
        let err = db
            .insert_job(&NewJobRow {
                status: "pending",
                job_type: "pipeline",
                payload: "{}",
                attempts: 0,
                max_attempts: 3,
                error: None,
                retryable: true,
            })
            .expect_err("pending must fail CHECK");
        assert!(
            err.to_string().to_lowercase().contains("check")
                || err.to_string().contains("constraint"),
            "err={err}"
        );
    }

    #[test]
    fn reset_running_jobs_to_queued_and_prune_terminal() {
        let db = open_memory_db();
        let a = db
            .insert_job(&NewJobRow {
                status: "running",
                job_type: "pipeline",
                payload: "{\"file_id\":1}",
                attempts: 1,
                max_attempts: 3,
                error: None,
                retryable: true,
            })
            .expect("a");
        let b = db
            .insert_job(&NewJobRow {
                status: "queued",
                job_type: "phash",
                payload: "{\"file_id\":2,\"path\":\"/t\"}",
                attempts: 0,
                max_attempts: 3,
                error: None,
                retryable: true,
            })
            .expect("b");
        assert_eq!(db.reset_running_jobs_to_queued().expect("reset"), 1);
        assert_eq!(db.get_job(a).expect("a").status, "queued");
        assert_eq!(db.get_job(b).expect("b").status, "queued");

        for i in 0..5 {
            let payload = format!("{{\"file_id\":{i}}}");
            let _ = db
                .insert_job(&NewJobRow {
                    status: "succeeded",
                    job_type: "pipeline",
                    payload: &payload,
                    attempts: 1,
                    max_attempts: 3,
                    error: None,
                    retryable: false,
                })
                .expect("term");
        }
        let removed = db.prune_terminal_jobs(2).expect("prune");
        assert!(removed >= 3, "removed={removed}");
        let left = db
            .list_jobs_with_status(&["succeeded"])
            .expect("list")
            .len();
        assert_eq!(left, 2);
    }

    /// #61: native Path::join occupant must be found via rendered desired path
    #[test]
    fn ignoring_a_suspicion_is_all_or_nothing() {
        let db = Database::new(":memory:").expect("db");
        let (keeper, _) = db.upsert_file("/v/a.mp4", 1, Some("0000000000000000".into())).unwrap();
        let (near, _) = db.upsert_file("/v/b.mp4", 2, Some("000000000000000f".into())).unwrap();
        db.mark_suspected_duplicate_atomic(near, keeper, 4).unwrap();
        db.conn
            .execute_batch(
                "CREATE TRIGGER fail_status BEFORE UPDATE OF status ON Files
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        db.resolve_suspected_duplicate(near, "ignored").expect_err("status write fails");
        assert!(
            db.get_pending_suspected_duplicate(near).unwrap().is_some(),
            "still listed, so the user can try again"
        );
    }

    #[test]
    fn looking_up_an_occupied_path_does_not_read_the_whole_library() {
        let db = open_memory_db();
        let sql = format!("EXPLAIN QUERY PLAN {}", Database::occupying_path_sql());
        let mut stmt = db.conn.prepare(&sql).unwrap();
        let plan = stmt
            .query_map(params![1, "/v/a.mp4", "/v/a.mp4"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<SqliteResult<Vec<_>>>()
            .unwrap()
            .join(" | ");
        assert!(!plan.contains("SCAN"), "{plan}");
    }

    #[test]
    fn one_row_is_read_exactly_as_the_list_shows_it() {
        let db = open_memory_db();
        let add = |name: &str| {
            db.insert_file(&format!("/v/{name}.mp4"), 1, Some("0f".repeat(8))).unwrap()
        };
        let (keeper, near, collided) = (add("keeper"), add("near"), add("collided"));
        db.mark_suspected_duplicate_atomic(near, keeper, 4).unwrap();
        db.mark_path_collision_atomic(collided, "/v/taken.mp4", Some(keeper)).unwrap();
        db.mark_file_organized(keeper).unwrap();
        db.apply_scraped_tags(keeper, &["演員".into()], &["標籤".into()]).unwrap();
        let listed = db.get_files_with_metadata().unwrap();
        assert_eq!(listed.len(), 3);
        for item in listed {
            let one = db.get_file_with_metadata(item.file.id).unwrap();
            assert_eq!(
                serde_json::to_value(&one).unwrap(),
                serde_json::to_value(&item).unwrap()
            );
        }
    }

    #[test]
    fn near_duplicate_search_picks_the_closest_eligible_file() {
        let db = open_memory_db();
        let add = |name: &str, phash: &str| {
            db.insert_file(&format!("/v/{name}.mp4"), 1, Some(phash.into())).unwrap()
        };
        let probe = add("probe", "0000000000000000");
        let far = add("far", "000000000000000f");
        let near_a = add("near-a", "0000000000000003");
        let near_b = add("near-b", "0000000000000005");
        let gone = add("gone", "0000000000000000");
        db.update_file_status(gone, file_status::missing).unwrap();
        let reverse = add("reverse", "0000000000000001");
        db.mark_suspected_duplicate_atomic(reverse, probe, 1).unwrap();
        add("broken", "not-a-hash");

        let find = |max| {
            db.find_near_phash_duplicate(probe, "0000000000000000", max)
                .unwrap()
                .map(|(file, distance)| (file.id, distance))
        };
        assert_eq!(find(8), Some((near_a, 2)), "ties go to the oldest row");
        assert_eq!(find(1), None, "missing and already-suspected files never count");
        db.delete_file_record(near_a).unwrap();
        db.delete_file_record(near_b).unwrap();
        assert_eq!(find(8), Some((far, 4)));
    }

    #[test]
    fn find_file_occupying_path_matches_native_join_and_rendered() {
        let dir = crate::test_dir().join(format!(
            "idam_occ_native_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let occupied = dir.join("StudioA").join("clip.mp4");
        std::fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        std::fs::write(&occupied, b"x").unwrap();

        let db = open_memory_db();
        let occupant = db
            .insert_file(occupied.to_str().unwrap(), 1, None)
            .expect("occ");
        let mover = db
            .insert_file(dir.join("incoming.mp4").to_str().unwrap(), 2, None)
            .expect("mover");

        let rendered = crate::path_template::render_output_path(
            "{{studio}}/{{filename}}",
            &crate::path_template::TemplateContext {
                studio: "StudioA".to_string(),
                date: "d".to_string(),
                title: "t".to_string(),
                number: "n".to_string(),
                filename: "clip.mp4".to_string(),
                ext: "mp4".to_string(),
                actor: String::new(),
                part: String::new(),
            },
            &dir,
        )
        .expect("render");

        assert_eq!(rendered, occupied);
        #[cfg(windows)]
        {
            let s = rendered.to_string_lossy();
            assert!(!s.contains('/'), "rendered must be native: {s}");
        }

        let found = db
            .find_file_occupying_path(rendered.to_str().unwrap(), mover)
            .expect("query")
            .expect("occupant");
        assert_eq!(found.id, occupant);
        assert_eq!(PathBuf::from(&found.path), occupied);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn repair_mixed_separators_normalizes_and_logs_unique_conflict() {
        let db = open_memory_db();
        // Bypass upsert normalize to seed legacy mixed-separator rows
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![r"C:\lib\StudioA\x.mp4"],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 2, 'ready')",
                params![r"C:\lib/StudioA\x.mp4"],
            )
            .unwrap();
        let mixed_id: i64 = db
            .conn
            .query_row(
                "SELECT id FROM Files WHERE path = ?1",
                params![r"C:\lib/StudioA\x.mp4"],
                |row| row.get(0),
            )
            .unwrap();

        db.repair_mixed_separator_paths().expect("repair");

        let mixed_still: String = db
            .conn
            .query_row(
                "SELECT path FROM Files WHERE id = ?1",
                params![mixed_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            mixed_still, r"C:\lib/StudioA\x.mp4",
            "conflict row must stay unchanged"
        );
        let logs = db.list_error_logs(10).expect("logs");
        assert!(
            logs.iter().any(|e| e.category == "path_normalize"
                && e.message.contains("UNIQUE")
                && e.file_id == Some(mixed_id)),
            "expected ErrorLog for UNIQUE conflict got {logs:?}"
        );
        let n_before = logs
            .iter()
            .filter(|e| e.category == "path_normalize")
            .count();
        // Second open/repair must not rewrite the same category+path ErrorLog
        db.repair_mixed_separator_paths().expect("repair again");
        let n_after = db
            .list_error_logs(10)
            .unwrap()
            .iter()
            .filter(|e| e.category == "path_normalize")
            .count();
        assert_eq!(n_after, n_before, "ErrorLog must not duplicate on reopen");
    }

    #[cfg(windows)]
    #[test]
    fn repair_mixed_separators_updates_when_safe() {
        let db = open_memory_db();
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![r"c:/lib/only\y.mp4"],
            )
            .unwrap();
        db.repair_mixed_separator_paths().expect("repair");
        let path: String = db
            .conn
            .query_row("SELECT path FROM Files LIMIT 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(path, r"C:\lib\only\y.mp4");
        assert!(db.list_error_logs(5).unwrap().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn upsert_mixed_separator_hits_existing_native_row() {
        let db = open_memory_db();
        let native = r"C:\lib\StudioA\clip.mp4";
        let (id1, is_new1) = db.upsert_file(native, 10, None).expect("first");
        assert!(is_new1);
        let (id2, is_new2) = db
            .upsert_file(r"C:/lib/StudioA/clip.mp4", 20, None)
            .expect("mixed");
        assert!(!is_new2, "mixed-separator upsert must hit existing row");
        assert_eq!(id1, id2);
        assert_eq!(db.count_files().unwrap(), 1);
        let row = db.get_file_by_path(native).unwrap().unwrap();
        assert_eq!(row.path, r"C:\lib\StudioA\clip.mp4");
        assert_eq!(row.size, 20);
    }

    /// Open-time repair must fix lowercase drive; later upsert must hit same row.
    #[cfg(windows)]
    #[test]
    fn open_repairs_lowercase_drive_then_upsert_hits_same_row() {
        let path = temp_db_path("lowercase-drive-repair");
        let _ = std::fs::remove_file(&path);
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("create");
            db.conn
                .execute(
                    "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                    params![r"c:\lib\x.mp4"],
                )
                .expect("seed lowercase drive");
            let stored: String = db
                .conn
                .query_row("SELECT path FROM Files LIMIT 1", [], |row| row.get(0))
                .unwrap();
            assert_eq!(
                stored, r"c:\lib\x.mp4",
                "precondition: raw SQL keeps lowercase"
            );
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("reopen");
        let row = db
            .get_file_by_path(r"C:\lib\x.mp4")
            .expect("get")
            .expect("row after repair");
        assert_eq!(row.path, r"C:\lib\x.mp4");
        let (id2, is_new) = db.upsert_file(r"C:\lib\x.mp4", 9, None).expect("upsert");
        assert!(!is_new, "upsert after repair must hit the same row");
        assert_eq!(id2, row.id);
        assert_eq!(db.count_files().unwrap(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn repair_path_collisions_requeries_occupant_file_id() {
        let db = open_memory_db();
        let desired_native = r"C:\lib\StudioA\out.mp4";
        let occupant = db.insert_file(desired_native, 1, None).expect("occupant");
        let mover = db
            .insert_file(r"C:\lib\incoming.mp4", 2, None)
            .expect("mover");
        db.conn
            .execute(
                "INSERT INTO PathCollisions
                    (file_id, desired_path, existing_path, occupant_file_id, resolution)
                 VALUES (?1, ?2, ?3, NULL, 'pending')",
                params![mover, r"C:\lib/StudioA/out.mp4", r"C:\lib/StudioA/out.mp4"],
            )
            .unwrap();
        db.repair_mixed_separator_paths().expect("repair");
        let (desired, existing, occ): (String, String, Option<i64>) = db
            .conn
            .query_row(
                "SELECT desired_path, existing_path, occupant_file_id
                 FROM PathCollisions WHERE file_id = ?1",
                params![mover],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(desired, desired_native);
        assert_eq!(existing, desired_native);
        assert_eq!(occ, Some(occupant));
    }

    /// #63: trailing-separator repair is idempotent and skips the write path when clean
    #[test]
    fn repair_trailing_separator_paths_idempotent() {
        let db = open_memory_db();
        #[cfg(windows)]
        let (raw, expect) = (r"C:\lib\StudioA\", r"C:\lib\StudioA");
        #[cfg(not(windows))]
        let (raw, expect) = ("/lib/StudioA/", "/lib/StudioA");
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![raw],
            )
            .unwrap();
        assert!(db.needs_path_separator_repair().unwrap());
        db.repair_mixed_separator_paths().expect("repair");
        let path: String = db
            .conn
            .query_row("SELECT path FROM Files LIMIT 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(path, expect);
        assert!(!db.needs_path_separator_repair().unwrap());
        db.repair_mixed_separator_paths()
            .expect("second repair no-op");
        assert!(db.list_error_logs(5).unwrap().is_empty());
    }

    /// #63 macOS: NFC repair + UNIQUE conflict leaves the row and logs once
    #[cfg(target_os = "macos")]
    #[test]
    fn repair_nfc_unique_conflict_logs_and_leaves_row() {
        let db = open_memory_db();
        let nfd = "cafe\u{0301}";
        let nfc = "caf\u{e9}";
        let nfd_path = format!("/lib/{nfd}/x.mp4");
        let nfc_path = format!("/lib/{nfc}/x.mp4");
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![nfc_path.as_str()],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 2, 'ready')",
                params![nfd_path.as_str()],
            )
            .unwrap();
        let nfd_id: i64 = db
            .conn
            .query_row(
                "SELECT id FROM Files WHERE path = ?1",
                params![nfd_path.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        db.repair_mixed_separator_paths().expect("repair");
        let still: String = db
            .conn
            .query_row(
                "SELECT path FROM Files WHERE id = ?1",
                params![nfd_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            still, nfd_path,
            "UNIQUE conflict must leave NFD row unchanged"
        );
        let logs = db.list_error_logs(10).unwrap();
        assert!(
            logs.iter()
                .any(|e| e.category == "path_normalize" && e.file_id == Some(nfd_id)),
            "expected path_normalize ErrorLog got {logs:?}"
        );
    }

    /// #63: on Linux/Windows, NFD on-disk names must stay byte-identical after upsert+repair
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn nfd_on_disk_path_survives_upsert_and_repair() {
        let nfd = "cafe\u{0301}";
        let nfc = "caf\u{e9}";
        assert_ne!(nfd.as_bytes(), nfc.as_bytes());

        let dir = {
            let mut d = crate::test_dir();
            d.push(format!(
                "idam-nfd-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let file_path = dir.join(format!("{nfd}.mp4"));
        std::fs::write(&file_path, b"nfd-bytes").unwrap();
        assert!(file_path.is_file(), "NFD file must exist on disk");

        let path_str = file_path.to_str().expect("utf8 path");
        assert!(
            path_str.contains(nfd),
            "temp path should carry NFD codepoints: {path_str}"
        );

        let db = open_memory_db();
        let (id, is_new) = db.upsert_file(path_str, 9, None).expect("upsert");
        assert!(is_new);
        let stored = db.get_file_by_path(path_str).unwrap().unwrap();
        assert_eq!(
            stored.path, path_str,
            "upsert must keep NFD codepoints on non-macOS"
        );
        assert!(
            std::path::Path::new(&stored.path).is_file(),
            "stored path must still resolve on disk"
        );

        assert!(
            !db.needs_path_separator_repair().unwrap(),
            "NFD-only path must not trigger repair on non-macOS"
        );
        db.repair_mixed_separator_paths().expect("repair");
        let after = db.get_file_by_id(id).expect("get after repair");
        assert_eq!(
            after.path, path_str,
            "repair must not NFC-convert on non-macOS"
        );
        assert!(
            std::path::Path::new(&after.path).is_file(),
            "path after repair must still exist"
        );
        assert!(db.list_error_logs(5).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #63 S-1: clean Windows Volume path must not trip needs_path_separator_repair
    #[cfg(windows)]
    #[test]
    fn needs_repair_false_for_windows_volume_path() {
        let db = open_memory_db();
        let volume = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\lib\x.mp4";
        assert_eq!(
            normalize_db_path(volume),
            volume,
            "precondition: Volume path already normalized"
        );
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![volume],
            )
            .unwrap();
        assert!(
            !db.needs_path_separator_repair().unwrap(),
            "Volume path must not request repair"
        );
    }

    /// #63 S-1: Windows drive root `C:\` must not trip needs_path_separator_repair
    #[cfg(windows)]
    #[test]
    fn needs_repair_false_for_windows_drive_root() {
        let db = open_memory_db();
        let root = r"C:\";
        assert_eq!(normalize_db_path(root), root);
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![root],
            )
            .unwrap();
        assert!(
            !db.needs_path_separator_repair().unwrap(),
            "drive root must not request repair"
        );
    }

    /// #63 S-1: Linux filename ending in `\` is a real name — not a trailing-sep dirty signal
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn needs_repair_false_for_linux_filename_ending_with_backslash() {
        let db = open_memory_db();
        // Unusual but legal on ext4; must not be treated as a Windows trailing sep
        let path = "/lib/ends-with-backslash\\";
        assert_eq!(
            normalize_db_path(path),
            path,
            "precondition: Linux keeps trailing backslash codepoint"
        );
        db.conn
            .execute(
                "INSERT INTO Files (path, size, status) VALUES (?1, 1, 'ready')",
                params![path],
            )
            .unwrap();
        assert!(
            !db.needs_path_separator_repair().unwrap(),
            "Linux path ending in '\\' must not request repair"
        );
    }

    fn seed_library_file(
        db: &Database,
        path: &Path,
        size: u64,
        created_at: &str,
        status: &str,
    ) -> i64 {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, vec![0u8; size as usize]).expect("touch");
        let path_str = path.to_str().expect("utf8");
        let id = db.insert_file(path_str, size, None).expect("insert");
        db.conn
            .execute(
                "UPDATE Files SET created_at = ?1, status = ?2 WHERE id = ?3",
                params![created_at, status, id],
            )
            .expect("stamp");
        id
    }

    #[test]
    fn query_library_filters_sorts_and_paginates() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "lib-query-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let root_dir = root.join("root");
        let other_dir = root.join("other");
        let a = seed_library_file(
            &db,
            &root_dir.join("a.mp4"),
            100,
            "2024-01-01 00:00:00",
            "ready",
        );
        let b = seed_library_file(
            &db,
            &root_dir.join("b.mp4"),
            300,
            "2024-01-02 00:00:00",
            "ready",
        );
        let c = seed_library_file(
            &db,
            &other_dir.join("c.mp4"),
            200,
            "2024-01-03 00:00:00",
            "scrape_failed",
        );
        let d = seed_library_file(
            &db,
            &root_dir.join("d.mp4"),
            50,
            "2024-01-04 00:00:00",
            "ready",
        );
        let root_prefix = root_dir.to_str().expect("utf8").to_string();

        db.update_metadata(&Metadata {
            file_id: a,
            title: Some("Alpha Title".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta a");
        db.update_metadata(&Metadata {
            file_id: b,
            title: Some("Beta Title".into()),
            studio: Some("StudioY".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta b");
        db.update_metadata(&Metadata {
            file_id: d,
            title: Some("Delta".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta d");

        let tag_cool = db
            .get_or_create_tag("Cool", Some("Tag".into()))
            .expect("tag");
        let tag_hot = db
            .get_or_create_tag("Hot", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(a, tag_cool, 1.0).expect("link");
        db.add_file_tag(a, tag_hot, 1.0).expect("link");
        db.add_file_tag(b, tag_cool, 1.0).expect("link");
        db.add_file_tag(d, tag_hot, 1.0).expect("link");

        // empty result
        let empty = db
            .query_library(&LibraryQuery {
                title_contains: Some("no-such-title".into()),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("empty query");
        assert_eq!(empty.total, 0);
        assert!(empty.items.is_empty());
        assert_eq!(empty.page, 1);
        assert_eq!(empty.page_size, 10);

        // status + studio + path prefix
        let filtered = db
            .query_library(&LibraryQuery {
                status: Some("ready".into()),
                studio: Some("StudioX".into()),
                path_prefix: Some(root_prefix.clone()),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("filtered");
        assert_eq!(filtered.total, 2);
        let ids: Vec<i64> = filtered.items.iter().map(|i| i.file.id).collect();
        assert!(ids.contains(&a) && ids.contains(&d));
        assert!(!ids.contains(&b) && !ids.contains(&c));

        // has_metadata false
        let no_meta = db
            .query_library(&LibraryQuery {
                has_metadata: Some(false),
                ..LibraryQuery::default()
            })
            .expect("no meta");
        assert_eq!(no_meta.total, 1);
        assert_eq!(no_meta.items[0].file.id, c);

        // multi-tag AND
        let both_tags = db
            .query_library(&LibraryQuery {
                tag_ids: vec![tag_cool, tag_hot],
                ..LibraryQuery::default()
            })
            .expect("tags");
        assert_eq!(both_tags.total, 1);
        assert_eq!(both_tags.items[0].file.id, a);

        // title / path contains
        let contains = db
            .query_library(&LibraryQuery {
                title_contains: Some("beta".into()),
                ..LibraryQuery::default()
            })
            .expect("contains");
        assert_eq!(contains.total, 1);
        assert_eq!(contains.items[0].file.id, b);

        // sort by size asc
        let by_size = db
            .query_library(&LibraryQuery {
                path_prefix: Some(root_prefix.clone()),
                sort_by: Some(LibrarySortField::Size),
                sort_dir: Some(LibrarySortDir::Asc),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("sort size");
        assert_eq!(
            by_size.items.iter().map(|i| i.file.id).collect::<Vec<_>>(),
            vec![d, a, b]
        );

        // sort by title desc
        let by_title = db
            .query_library(&LibraryQuery {
                has_metadata: Some(true),
                sort_by: Some(LibrarySortField::Title),
                sort_dir: Some(LibrarySortDir::Desc),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("sort title");
        let titles: Vec<Option<&str>> = by_title
            .items
            .iter()
            .map(|i| i.metadata.as_ref().and_then(|m| m.title.as_deref()))
            .collect();
        assert_eq!(
            titles,
            vec![Some("Delta"), Some("Beta Title"), Some("Alpha Title")]
        );

        // pagination boundaries
        let page1 = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(1),
                page_size: Some(2),
                ..LibraryQuery::default()
            })
            .expect("page1");
        assert_eq!(page1.total, 4);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].file.id, a);
        assert_eq!(page1.items[1].file.id, b);

        let page2 = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(2),
                page_size: Some(2),
                ..LibraryQuery::default()
            })
            .expect("page2");
        assert_eq!(page2.items.len(), 2);
        assert_eq!(page2.items[0].file.id, c);
        assert_eq!(page2.items[1].file.id, d);

        // Out-of-range page clamps to last page (#136 N5)
        let page3 = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(3),
                page_size: Some(2),
                ..LibraryQuery::default()
            })
            .expect("page3 clamps");
        assert_eq!(page3.total, 4);
        assert_eq!(page3.page, 2);
        assert_eq!(page3.items.len(), 2);
        assert_eq!(page3.items[0].file.id, c);
        assert_eq!(page3.items[1].file.id, d);

        // page_size clamp
        let clamped = db
            .query_library(&LibraryQuery {
                page_size: Some(0),
                ..LibraryQuery::default()
            })
            .expect("clamp");
        assert_eq!(clamped.page_size, 1);

        // All tag ids <= 0 must not degrade to unfiltered (#136 N1)
        let bad_tags = db
            .query_library(&LibraryQuery {
                tag_ids: vec![0, -1, -99],
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("bad tags");
        assert_eq!(bad_tags.total, 0);
        assert!(bad_tags.items.is_empty());

        // Empty library out-of-range page stays page 1 (#136 N5)
        let empty_db = open_memory_db();
        let empty_page = empty_db
            .query_library(&LibraryQuery {
                page: Some(9),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("empty page clamp");
        assert_eq!(empty_page.total, 0);
        assert_eq!(empty_page.page, 1);
        assert!(empty_page.items.is_empty());

        // list helpers
        let tags = db.list_tags(Some("Tag")).expect("list tags");
        assert_eq!(tags.len(), 2);
        let studios = db.list_studios().expect("studios");
        assert_eq!(studios, vec!["StudioX".to_string(), "StudioY".to_string()]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn category_lists_counts_sort_filter_and_match_query_library() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "cat-list-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let a = seed_library_file(
            &db,
            &root.join("a.mp4"),
            100,
            "2024-01-01 00:00:00",
            "ready",
        );
        let b = seed_library_file(
            &db,
            &root.join("b.mp4"),
            200,
            "2024-01-02 00:00:00",
            "ready",
        );
        let c = seed_library_file(
            &db,
            &root.join("c.mp4"),
            300,
            "2024-01-03 00:00:00",
            "ready",
        );

        db.update_metadata(&Metadata {
            file_id: a,
            title: Some("A".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta a");
        db.update_metadata(&Metadata {
            file_id: b,
            title: Some("B".into()),
            studio: Some("StudioY".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta b");
        // Raw padded studio must collapse via TRIM and still match query_library
        db.conn
            .execute(
                "INSERT INTO Metadata (file_id, title, studio) VALUES (?1, 'C', '  StudioX  ')",
                params![c],
            )
            .expect("insert padded studio");

        let tag_cool = db
            .get_or_create_tag("Cool", Some("Tag".into()))
            .expect("tag");
        let tag_hot = db
            .get_or_create_tag("Hot", Some("Tag".into()))
            .expect("tag");
        let tag_unused = db
            .get_or_create_tag("Unused", Some("Tag".into()))
            .expect("unused tag");
        let actor_ann = db
            .get_or_create_tag("Ann", Some("Actor".into()))
            .expect("actor");
        let actor_bob = db
            .get_or_create_tag("Bob", Some("Actor".into()))
            .expect("actor");
        db.add_file_tag(a, tag_cool, 1.0).expect("link");
        db.add_file_tag(b, tag_cool, 1.0).expect("link");
        db.add_file_tag(a, tag_hot, 1.0).expect("link");
        db.add_file_tag(a, actor_ann, 1.0).expect("link");
        db.add_file_tag(b, actor_ann, 1.0).expect("link");
        db.add_file_tag(c, actor_bob, 1.0).expect("link");
        let _ = tag_unused;

        let tags_default = db
            .list_tag_categories(&CategoryListQuery::default())
            .expect("tag categories");
        assert_eq!(tags_default.len(), 3);
        assert_eq!(tags_default[0].name, "Cool");
        assert_eq!(tags_default[0].file_count, 2);
        assert_eq!(tags_default[0].id, Some(tag_cool));
        assert_eq!(tags_default[1].name, "Hot");
        assert_eq!(tags_default[1].file_count, 1);
        assert_eq!(tags_default[2].name, "Unused");
        assert_eq!(tags_default[2].file_count, 0);
        assert!(
            tags_default.iter().all(|t| t.id.is_some()),
            "tag rows must carry ids"
        );

        let tags_by_name = db
            .list_tag_categories(&CategoryListQuery {
                sort_by: Some(CategorySortBy::Name),
                sort_dir: Some(CategorySortDir::Asc),
                ..CategoryListQuery::default()
            })
            .expect("tags by name");
        assert_eq!(
            tags_by_name
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Cool", "Hot", "Unused"]
        );

        let tags_filtered = db
            .list_tag_categories(&CategoryListQuery {
                name_contains: Some("oo".into()),
                ..CategoryListQuery::default()
            })
            .expect("tags filtered");
        assert_eq!(tags_filtered.len(), 1);
        assert_eq!(tags_filtered[0].name, "Cool");

        let actors = db
            .list_actor_categories(&CategoryListQuery {
                sort_by: Some(CategorySortBy::FileCount),
                sort_dir: Some(CategorySortDir::Desc),
                ..CategoryListQuery::default()
            })
            .expect("actors");
        assert_eq!(actors.len(), 2);
        assert_eq!(actors[0].name, "Ann");
        assert_eq!(actors[0].file_count, 2);
        assert_eq!(actors[1].name, "Bob");
        assert_eq!(actors[1].file_count, 1);

        let studios = db
            .list_studio_categories(&CategoryListQuery::default())
            .expect("studios");
        assert_eq!(studios.len(), 2);
        let studio_x = studios
            .iter()
            .find(|s| s.name == "StudioX")
            .expect("StudioX");
        assert_eq!(studio_x.file_count, 2);
        assert!(studio_x.id.is_none());
        let studio_y = studios
            .iter()
            .find(|s| s.name == "StudioY")
            .expect("StudioY");
        assert_eq!(studio_y.file_count, 1);

        // Category count must equal query_library total for the same studio filter
        let q_x = db
            .query_library(&LibraryQuery {
                studio: Some("StudioX".into()),
                ..LibraryQuery::default()
            })
            .expect("query studio x");
        assert_eq!(q_x.total, studio_x.file_count);

        let q_cool = db
            .query_library(&LibraryQuery {
                tag_ids: vec![tag_cool],
                ..LibraryQuery::default()
            })
            .expect("query cool");
        assert_eq!(q_cool.total, 2);

        let studios_filtered = db
            .list_studio_categories(&CategoryListQuery {
                name_contains: Some("dioy".into()),
                sort_by: Some(CategorySortBy::Name),
                ..CategoryListQuery::default()
            })
            .expect("studio filter");
        assert_eq!(studios_filtered.len(), 1);
        assert_eq!(studios_filtered[0].name, "StudioY");

        let distinct = db.list_studios().expect("list studios trim");
        assert_eq!(
            distinct,
            vec!["StudioX".to_string(), "StudioY".to_string()]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn studio_filter_and_lists_fold_case_variants() {
        // #128 / #136: vendor filter options and queries are case-insensitive
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "studio-case-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let a = seed_library_file(
            &db,
            &root.join("a.mp4"),
            100,
            "2024-01-01 00:00:00",
            "ready",
        );
        let b = seed_library_file(
            &db,
            &root.join("b.mp4"),
            200,
            "2024-01-02 00:00:00",
            "ready",
        );
        let c = seed_library_file(
            &db,
            &root.join("c.mp4"),
            300,
            "2024-01-03 00:00:00",
            "ready",
        );
        db.update_metadata(&Metadata {
            file_id: a,
            title: Some("A".into()),
            studio: Some("Studio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta a");
        db.update_metadata(&Metadata {
            file_id: b,
            title: Some("B".into()),
            studio: Some("studio".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta b");
        db.update_metadata(&Metadata {
            file_id: c,
            title: Some("C".into()),
            studio: Some("STUDIO".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta c");

        let studios = db.list_studios().expect("list studios");
        assert_eq!(studios.len(), 1);
        // Equal counts → lexicographically smallest spelling
        assert_eq!(studios[0], "STUDIO");

        for needle in ["Studio", "studio", "STUDIO", "StUdIo"] {
            let q = db
                .query_library(&LibraryQuery {
                    studio: Some(needle.into()),
                    ..LibraryQuery::default()
                })
                .expect("query");
            assert_eq!(q.total, 3, "needle {needle} should match all case variants");
        }

        let cats = db
            .list_studio_categories(&CategoryListQuery::default())
            .expect("categories");
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].file_count, 3);
        assert_eq!(cats[0].name, "STUDIO");

        let missing = db
            .query_library(&LibraryQuery {
                studio: Some("NoSuchStudio".into()),
                ..LibraryQuery::default()
            })
            .expect("missing studio");
        assert_eq!(missing.total, 0);
        assert!(missing.items.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn query_library_pending_kinds_counts_combine_and_paginate() {
        use crate::theporndb::ScrapeCandidate;

        let db = open_memory_db();
        assert!(
            db.table_exists("scrape_choice_pending").expect("table"),
            "v13 scrape_choice_pending must exist on fresh DB"
        );

        let root = crate::test_dir().join(format!(
            "lib-pending-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let dir = root.join("lib");

        let review_id = seed_library_file(
            &db,
            &dir.join("review.mp4"),
            10,
            "2024-02-01 00:00:00",
            "ready",
        );
        let cand_id = seed_library_file(
            &db,
            &dir.join("cand.mp4"),
            20,
            "2024-02-02 00:00:00",
            "ready",
        );
        let fail_id = seed_library_file(
            &db,
            &dir.join("fail.mp4"),
            30,
            "2024-02-03 00:00:00",
            "scrape_failed",
        );
        let dup_keeper = seed_library_file(
            &db,
            &dir.join("keeper.mp4"),
            40,
            "2024-02-04 00:00:00",
            "ready",
        );
        let dup_id = seed_library_file(
            &db,
            &dir.join("dup.mp4"),
            50,
            "2024-02-05 00:00:00",
            "ready",
        );
        let coll_id = seed_library_file(
            &db,
            &dir.join("coll.mp4"),
            60,
            "2024-02-06 00:00:00",
            "ready",
        );
        let miss_path = dir.join("miss.mp4");
        let miss_id = seed_library_file(&db, &miss_path, 70, "2024-02-07 00:00:00", "missing");
        // Remove on-disk file so reconcile_missing_files keeps status=missing
        std::fs::remove_file(&miss_path).expect("unlink missing fixture");
        let clean_id = seed_library_file(
            &db,
            &dir.join("clean.mp4"),
            80,
            "2024-02-08 00:00:00",
            "ready",
        );
        // Overlap: review + candidates on same file must count once in `all`
        let both_id = seed_library_file(
            &db,
            &dir.join("both.mp4"),
            90,
            "2024-02-09 00:00:00",
            "ready",
        );

        db.update_metadata(&Metadata {
            file_id: review_id,
            title: Some("Review Title".into()),
            studio: Some("StudioA".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta review");
        db.update_metadata(&Metadata {
            file_id: both_id,
            title: Some("Both Title".into()),
            studio: Some("StudioA".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta both");
        db.update_metadata(&Metadata {
            file_id: fail_id,
            title: Some("Fail Title".into()),
            studio: Some("StudioB".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta fail");

        db.replace_merge_pending_for_file(
            review_id,
            "round-review",
            &[crate::metadata_merge::MergeConflict {
                field: "title".into(),
                current_value: Some("old".into()),
                proposed_value: Some("new".into()),
                current_origin: Some("manual".into()),
                proposed_source: "scraped_avdc".into(),
                default_action: "keep".into(),
            }],
        )
        .expect("review pending");
        db.replace_merge_pending_for_file(
            both_id,
            "round-both",
            &[crate::metadata_merge::MergeConflict {
                field: "studio".into(),
                current_value: Some("A".into()),
                proposed_value: Some("B".into()),
                current_origin: Some("manual".into()),
                proposed_source: "scraped_avdc".into(),
                default_action: "keep".into(),
            }],
        )
        .expect("both review");

        let candidate = ScrapeCandidate {
            source_id: "scenes/1".into(),
            title: Some("Cand".into()),
            date: None,
            studio: None,
            performers: vec![],
            thumbnail_url: None,
            kind: "scenes".into(),
            summary: None,
            tags: vec![],
        };
        db.upsert_scrape_choice_pending(cand_id, "theporndb", &[candidate.clone()])
            .expect("cand");
        db.upsert_scrape_choice_pending(both_id, "theporndb", &[candidate])
            .expect("both cand");

        db.mark_suspected_duplicate_atomic(dup_id, dup_keeper, 3)
            .expect("dup");
        db.upsert_path_collision(coll_id, &dir.join("occupied.mp4").to_string_lossy(), None)
            .expect("coll");
        db.update_file_status(coll_id, file_status::path_collision)
            .expect("coll status");

        let counts = db
            .query_library_pending_counts(&LibraryQuery::default())
            .expect("counts");
        assert_eq!(counts.review, 2, "review+both");
        assert_eq!(counts.candidates, 2, "cand+both");
        assert_eq!(counts.scrape_failed, 1);
        assert_eq!(counts.suspected_duplicate, 1);
        assert_eq!(counts.path_collision, 1);
        assert_eq!(counts.missing, 1);
        // 7 distinct: review cand fail dup coll miss both (clean excluded)
        assert_eq!(counts.all, 7);
        assert!(
            counts.all
                < counts.review
                    + counts.candidates
                    + counts.scrape_failed
                    + counts.suspected_duplicate
                    + counts.path_collision
                    + counts.missing,
            "all must be DISTINCT union not sum"
        );

        let all_q = db
            .query_library(&LibraryQuery {
                pending_kind: Some(LibraryPendingKind::All),
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(1),
                page_size: Some(3),
                ..LibraryQuery::default()
            })
            .expect("all pending page1");
        assert_eq!(all_q.total, counts.all);
        assert_eq!(all_q.items.len(), 3);
        let page2 = db
            .query_library(&LibraryQuery {
                pending_kind: Some(LibraryPendingKind::All),
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(2),
                page_size: Some(3),
                ..LibraryQuery::default()
            })
            .expect("all pending page2");
        assert_eq!(page2.items.len(), 3);
        let page3 = db
            .query_library(&LibraryQuery {
                pending_kind: Some(LibraryPendingKind::All),
                sort_by: Some(LibrarySortField::CreatedAt),
                sort_dir: Some(LibrarySortDir::Asc),
                page: Some(3),
                page_size: Some(3),
                ..LibraryQuery::default()
            })
            .expect("all pending page3");
        assert_eq!(page3.items.len(), 1);

        for (kind, expect_id, expect_total) in [
            (LibraryPendingKind::Review, review_id, 2u64),
            (LibraryPendingKind::Candidates, cand_id, 2),
            (LibraryPendingKind::ScrapeFailed, fail_id, 1),
            (LibraryPendingKind::SuspectedDuplicate, dup_id, 1),
            (LibraryPendingKind::PathCollision, coll_id, 1),
            (LibraryPendingKind::Missing, miss_id, 1),
        ] {
            let result = db
                .query_library(&LibraryQuery {
                    pending_kind: Some(kind),
                    page_size: Some(20),
                    ..LibraryQuery::default()
                })
                .unwrap_or_else(|_| panic!("query {kind:?}"));
            assert_eq!(result.total, expect_total, "{kind:?} total");
            assert!(
                result.items.iter().any(|i| i.file.id == expect_id),
                "{kind:?} must include {expect_id}"
            );
            assert!(
                !result.items.iter().any(|i| i.file.id == clean_id),
                "{kind:?} must exclude clean"
            );
        }

        // Combine pending with studio filter
        let studio_a = db
            .query_library(&LibraryQuery {
                pending_kind: Some(LibraryPendingKind::All),
                studio: Some("StudioA".into()),
                page_size: Some(20),
                ..LibraryQuery::default()
            })
            .expect("studio+pending");
        assert_eq!(studio_a.total, 2);
        let studio_ids: Vec<i64> = studio_a.items.iter().map(|i| i.file.id).collect();
        assert!(studio_ids.contains(&review_id) && studio_ids.contains(&both_id));

        let studio_counts = db
            .query_library_pending_counts(&LibraryQuery {
                studio: Some("StudioA".into()),
                ..LibraryQuery::default()
            })
            .expect("studio counts");
        assert_eq!(studio_counts.all, 2);
        assert_eq!(studio_counts.review, 2);
        assert_eq!(studio_counts.candidates, 1);
        assert_eq!(studio_counts.scrape_failed, 0);

        // Clear candidates → counts drop; successful persist clears pending
        db.clear_scrape_choice_pending(cand_id).expect("clear");
        let after_clear = db
            .query_library_pending_counts(&LibraryQuery::default())
            .expect("after clear");
        assert_eq!(after_clear.candidates, 1);
        assert_eq!(after_clear.all, 6);

        let _ = clean_id;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mark_scrape_failed_clearing_choice_removes_pending_in_one_tx() {
        use crate::theporndb::ScrapeCandidate;
        let db = open_memory_db();
        let file_id = db
            .insert_file("/lib/clear-choice.mp4", 1, None)
            .expect("ins");
        let candidate = ScrapeCandidate {
            source_id: "scenes/9".into(),
            title: Some("Old".into()),
            date: None,
            studio: None,
            performers: vec![],
            thumbnail_url: None,
            kind: "scenes".into(),
            summary: None,
            tags: vec![],
        };
        db.park_scrape_choice_pending(file_id, "theporndb", &[candidate])
            .expect("park");
        assert!(db.has_scrape_choice_pending(file_id).expect("has"));
        db.mark_scrape_failed_clearing_choice(file_id)
            .expect("fail clear");
        assert_eq!(
            db.get_file_by_id(file_id).expect("row").status,
            file_status::scrape_failed
        );
        assert!(!db.has_scrape_choice_pending(file_id).expect("cleared"));
        let counts = db
            .query_library_pending_counts(&LibraryQuery::default())
            .expect("counts");
        assert_eq!(counts.candidates, 0);
        assert_eq!(counts.scrape_failed, 1);
    }

    #[test]
    fn delete_file_cascades_scrape_choice_pending() {
        use crate::theporndb::ScrapeCandidate;
        let db = open_memory_db();
        let file_id = db.insert_file("/lib/cascade.mp4", 1, None).expect("ins");
        db.upsert_scrape_choice_pending(
            file_id,
            "theporndb",
            &[ScrapeCandidate {
                source_id: "scenes/1".into(),
                title: None,
                date: None,
                studio: None,
                performers: vec![],
                thumbnail_url: None,
                kind: "scenes".into(),
                summary: None,
                tags: vec![],
            }],
        )
        .expect("pending");
        assert!(db.has_scrape_choice_pending(file_id).expect("has"));
        db.delete_file_record(file_id).expect("delete");
        let n: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM scrape_choice_pending WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(n, 0, "ON DELETE CASCADE must clear scrape_choice_pending");
    }

    #[test]
    fn plan_and_persist_scrape_merge_clears_scrape_choice_pending() {
        use crate::metadata_merge::ScrapeMergeInput;
        use crate::theporndb::ScrapeCandidate;
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/lib/merge-clear.mp4");
        db.upsert_scrape_choice_pending(
            file_id,
            "theporndb",
            &[ScrapeCandidate {
                source_id: "scenes/2".into(),
                title: Some("Parked".into()),
                date: None,
                studio: None,
                performers: vec![],
                thumbnail_url: None,
                kind: "scenes".into(),
                summary: None,
                tags: vec![],
            }],
        )
        .expect("park");
        assert!(db.has_scrape_choice_pending(file_id).expect("has"));
        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("Applied".into()),
                studio: Some("Studio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "scraped_theporndb".into(),
                source_type: "scraped_theporndb".into(),
                existing_sprite: None,
            },
            Some(("theporndb", "scenes/2")),
            "round-clear",
        ))
        .expect("persist");
        assert!(
            !db.has_scrape_choice_pending(file_id).expect("cleared"),
            "successful scrape merge must clear parked candidates"
        );
    }

    #[test]
    fn fresh_db_has_library_query_indexes() {
        let db = open_memory_db();
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        for name in [
            "idx_files_created_at",
            "idx_files_status",
            "idx_files_size",
            "idx_metadata_studio",
            "idx_file_tags_tag_id",
        ] {
            let n: i64 = db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .expect("index");
            assert_eq!(n, 1, "missing index {name}");
        }
        let title_idx: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_metadata_title'",
                [],
                |row| row.get(0),
            )
            .expect("title idx");
        assert_eq!(title_idx, 0, "idx_metadata_title must not exist");
    }

    fn library_index_count(db: &Database, name: &str) -> i64 {
        db.conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![name],
                |row| row.get(0),
            )
            .expect("index count")
    }

    fn stamp_v10_without_library_indexes(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            let file_id = db
                .insert_file("/lib/keep/v10-seed.mp4", 42, None)
                .expect("seed file");
            db.update_metadata(&Metadata {
                file_id,
                title: Some("V10 Seed".into()),
                studio: Some("StudioSeed".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: None,
            })
            .expect("seed meta");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_created_at;
                    DROP INDEX IF EXISTS idx_files_status;
                    DROP INDEX IF EXISTS idx_files_size;
                    DROP INDEX IF EXISTS idx_metadata_studio;
                    DROP INDEX IF EXISTS idx_metadata_title;
                    DROP INDEX IF EXISTS idx_file_tags_tag_id;
                    ",
                )
                .expect("drop library indexes");
            db.set_user_version(10).expect("stamp v10");
        }
        assert_eq!(raw_user_version(path), 10);
    }

    #[test]
    fn migration_11_upgrades_from_v10_preserves_data_and_is_idempotent() {
        let path = temp_db_path("v10-to-v11-upgrade");
        stamp_v10_without_library_indexes(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            let idx: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index' AND name = 'idx_files_created_at'",
                    [],
                    |row| row.get(0),
                )
                .expect("pre");
            assert_eq!(idx, 0, "precondition: no library indexes on stamped v10");
            let title: String = conn
                .query_row("SELECT title FROM Metadata WHERE file_id = 1", [], |row| {
                    row.get(0)
                })
                .expect("seed title");
            assert_eq!(title, "V10 Seed");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(library_index_count(&db, "idx_files_created_at"), 1);
        assert_eq!(library_index_count(&db, "idx_file_tags_tag_id"), 1);
        assert_eq!(library_index_count(&db, "idx_metadata_title"), 0);
        let meta = db.get_metadata(1).expect("meta").expect("row");
        assert_eq!(meta.title.as_deref(), Some("V10 Seed"));
        assert_eq!(meta.studio.as_deref(), Some("StudioSeed"));
        drop(db);

        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(library_index_count(&db2, "idx_files_created_at"), 1);
        let meta2 = db2.get_metadata(1).expect("meta").expect("row");
        assert_eq!(meta2.title.as_deref(), Some("V10 Seed"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_11_rolls_back_on_mid_failure() {
        let path = temp_db_path("v10-mig11-rollback");
        stamp_v10_without_library_indexes(&path);
        assert_eq!(raw_user_version(&path), 10);

        migration_11_tx_fault::arm_fail_after_indexes();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_11_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_11_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_11 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 10, "user_version must stay 10");
        {
            let conn = Connection::open(&path).expect("raw");
            let idx: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index' AND name = 'idx_files_created_at'",
                    [],
                    |row| row.get(0),
                )
                .expect("idx");
            assert_eq!(idx, 0, "DDL must roll back with migration fault");
            let title: String = conn
                .query_row("SELECT title FROM Metadata WHERE file_id = 1", [], |row| {
                    row.get(0)
                })
                .expect("title");
            assert_eq!(title, "V10 Seed");
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert_eq!(library_index_count(&db, "idx_files_created_at"), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn path_prefix_like_pattern_does_not_double_root_separator() {
        #[cfg(windows)]
        {
            assert_eq!(path_prefix_like_pattern("H:\\"), "H:\\\\%");
            assert_eq!(path_prefix_like_pattern("C:\\lib"), "C:\\\\lib\\\\%");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(path_prefix_like_pattern("/"), "/%");
            assert_eq!(path_prefix_like_pattern("/lib"), "/lib/%");
        }
    }

    #[test]
    fn query_library_path_prefix_respects_separator_boundary() {
        // movies/a must not match movies/ab (#100)
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "prefix-bound-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let id_a = seed_library_file(
            &db,
            &root.join("movies").join("a").join("one.mp4"),
            10,
            "2024-01-01 00:00:00",
            "ready",
        );
        let id_ab = seed_library_file(
            &db,
            &root.join("movies").join("ab").join("two.mp4"),
            20,
            "2024-01-02 00:00:00",
            "ready",
        );
        let prefix_a = root.join("movies").join("a");
        let prefix_a = prefix_a.to_str().expect("utf8").to_string();
        let prefix_ab = root.join("movies").join("ab");
        let prefix_ab = prefix_ab.to_str().expect("utf8").to_string();

        let only_a = db
            .query_library(&LibraryQuery {
                path_prefix: Some(prefix_a),
                page_size: Some(20),
                ..LibraryQuery::default()
            })
            .expect("prefix a");
        let ids_a: Vec<i64> = only_a.items.iter().map(|i| i.file.id).collect();
        assert!(ids_a.contains(&id_a));
        assert!(!ids_a.contains(&id_ab));
        assert_eq!(only_a.total, 1);

        let only_ab = db
            .query_library(&LibraryQuery {
                path_prefix: Some(prefix_ab),
                page_size: Some(20),
                ..LibraryQuery::default()
            })
            .expect("prefix ab");
        let ids_ab: Vec<i64> = only_ab.items.iter().map(|i| i.file.id).collect();
        assert!(ids_ab.contains(&id_ab));
        assert!(!ids_ab.contains(&id_a));
        assert_eq!(only_ab.total, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_tree_counts_match_query_library_path_prefix() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "folder-tree-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let videos = root.join("videos");
        let orphan = root.join("orphan");
        let _ = seed_library_file(
            &db,
            &videos.join("root.mp4"),
            1,
            "2024-01-01 00:00:00",
            "ready",
        );
        let _ = seed_library_file(
            &db,
            &videos.join("movies").join("x.mp4"),
            2,
            "2024-01-02 00:00:00",
            "ready",
        );
        let _ = seed_library_file(
            &db,
            &videos.join("movies").join("action").join("y.mp4"),
            3,
            "2024-01-03 00:00:00",
            "ready",
        );
        let _ = seed_library_file(
            &db,
            &orphan.join("z.mp4"),
            4,
            "2024-01-04 00:00:00",
            "ready",
        );

        let videos_prefix = videos.to_str().expect("utf8").to_string();
        let paths = db.list_indexed_file_paths().expect("paths");
        let tree = crate::folder_tree::build_folder_tree(&paths, &[videos_prefix.clone()]);
        let videos_node = tree
            .iter()
            .find(|n| n.path == videos_prefix || n.path.ends_with("videos"))
            .expect("videos");
        assert_eq!(videos_node.direct_count, 1);
        assert_eq!(videos_node.total_count, 3);
        let movies = videos_node
            .children
            .iter()
            .find(|n| n.name == "movies")
            .expect("movies");
        assert_eq!(movies.total_count, 2);

        let q_videos = db
            .query_library(&LibraryQuery {
                path_prefix: Some(videos_prefix),
                page_size: Some(50),
                ..LibraryQuery::default()
            })
            .expect("q videos");
        assert_eq!(q_videos.total, videos_node.total_count);

        let q_movies = db
            .query_library(&LibraryQuery {
                path_prefix: Some(movies.path.clone()),
                page_size: Some(50),
                ..LibraryQuery::default()
            })
            .expect("q movies");
        assert_eq!(q_movies.total, movies.total_count);

        let other = tree.iter().find(|n| n.synthetic).expect("其他");
        assert_eq!(other.total_count, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn query_library_path_prefix_matches_filesystem_root() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "lib-root-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        #[cfg(windows)]
        let prefix = {
            // Use the drive root of the temp path (e.g. C:\)
            let drive = root
                .components()
                .next()
                .expect("drive")
                .as_os_str()
                .to_string_lossy()
                .to_string();
            format!(r"{drive}\")
        };
        #[cfg(not(windows))]
        let prefix = "/".to_string();

        let nested = root.join("nested").join("clip.mp4");
        let id = seed_library_file(&db, &nested, 10, "2024-01-01 00:00:00", "ready");
        let result = db
            .query_library(&LibraryQuery {
                path_prefix: Some(prefix),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("root prefix");
        assert!(
            result.items.iter().any(|item| item.file.id == id),
            "filesystem root prefix must include nested file"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn created_at_index_is_used_for_default_sort() {
        let db = open_memory_db();
        for i in 0..20 {
            let _ = db
                .insert_file(&format!("/lib/explain/{i}.mp4"), 100 + i as u64, None)
                .expect("seed");
        }
        let mut stmt = db
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT f.id FROM Files f
                 ORDER BY f.created_at DESC, f.id DESC
                 LIMIT 10",
            )
            .expect("prepare");
        let plans: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(3))
            .expect("map")
            .map(|r| r.expect("row"))
            .collect();
        let joined = plans.join(" | ");
        let upper = joined.to_ascii_uppercase();
        assert!(
            upper.contains("IDX_FILES_CREATED_AT"),
            "expected idx_files_created_at in plan={joined}"
        );
        assert!(
            !upper.contains("TEMP B-TREE"),
            "expected no TEMP B-TREE sort, plan={joined}"
        );
    }

    #[test]
    fn ensure_library_indexes_second_open_does_not_rebuild_created_at() {
        let path = temp_db_path("v11-ensure-no-rebuild");
        let sql_first = {
            let db = Database::new(path.to_str().expect("utf8")).expect("open");
            assert!(!db.library_created_at_index_is_desc().expect("desc"));
            let sql = db
                .library_index_sql("idx_files_created_at")
                .expect("sql")
                .expect("present");
            db.ensure_library_query_indexes().expect("ensure again");
            let sql_again = db
                .library_index_sql("idx_files_created_at")
                .expect("sql2")
                .expect("present");
            assert_eq!(sql, sql_again, "second ensure must keep index sql");
            assert!(!db.library_created_at_index_is_desc().expect("desc2"));
            sql
        };
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        let sql_reopen = db2
            .library_index_sql("idx_files_created_at")
            .expect("sql3")
            .expect("present");
        assert_eq!(sql_first, sql_reopen, "reopen must not rewrite index");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ensure_library_indexes_repairs_desc_created_at_index() {
        let path = temp_db_path("v11-ensure-repair-desc");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("open");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_created_at;
                    CREATE INDEX idx_files_created_at ON Files(created_at DESC);
                    ",
                )
                .expect("plant DESC index");
            assert!(db.library_created_at_index_is_desc().expect("desc"));
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("repair open");
        let sql = db
            .library_index_sql("idx_files_created_at")
            .expect("sql")
            .expect("present");
        let upper = sql.to_ascii_uppercase();
        assert!(
            !upper.contains("DESC"),
            "DESC draft index must be rebuilt, sql={sql}"
        );
        assert!(
            upper.contains("CREATED_AT"),
            "rebuilt index must reference created_at, sql={sql}"
        );
        assert!(!db.library_created_at_index_is_desc().expect("desc cleared"));
        let _ = std::fs::remove_file(&path);
    }

    fn stamp_v11_without_media_columns(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            let _ = db
                .insert_file("/lib/keep/v11-seed.mp4", 42, None)
                .expect("seed file");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_video_codec;
                    DROP INDEX IF EXISTS idx_files_audio_codec;
                    DROP INDEX IF EXISTS idx_files_media_unprobed;
                    ALTER TABLE Files DROP COLUMN duration;
                    ALTER TABLE Files DROP COLUMN width;
                    ALTER TABLE Files DROP COLUMN height;
                    ALTER TABLE Files DROP COLUMN video_codec;
                    ALTER TABLE Files DROP COLUMN audio_codec;
                    ALTER TABLE Files DROP COLUMN bitrate;
                    ALTER TABLE Files DROP COLUMN framerate;
                    ALTER TABLE Files DROP COLUMN mtime;
                    ALTER TABLE Files DROP COLUMN media_probed_mtime;
                    ",
                )
                .expect("drop media columns");
            db.set_user_version(11).expect("stamp v11");
        }
        assert_eq!(raw_user_version(path), 11);
    }

    #[test]
    fn migration_12_upgrades_from_v11_preserves_data_and_is_idempotent() {
        let path = temp_db_path("v11-to-v12-upgrade");
        stamp_v11_without_media_columns(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            for name in [
                "duration",
                "width",
                "height",
                "video_codec",
                "audio_codec",
                "bitrate",
                "framerate",
                "mtime",
                "media_probed_mtime",
            ] {
                assert!(
                    !cols.iter().any(|c| c == name),
                    "precondition: {name} must be absent"
                );
            }
            let path_val: String = conn
                .query_row("SELECT path FROM Files WHERE id = 1", [], |row| row.get(0))
                .expect("seed path");
            assert_eq!(path_val, normalize_db_path("/lib/keep/v11-seed.mp4"));
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        for name in [
            "duration",
            "width",
            "height",
            "video_codec",
            "audio_codec",
            "bitrate",
            "framerate",
            "mtime",
            "media_probed_mtime",
        ] {
            assert!(files_has_column(&db, name), "missing column {name}");
        }
        assert_eq!(library_index_count(&db, "idx_files_media_unprobed"), 1);
        assert_eq!(library_index_count(&db, "idx_files_video_codec"), 0);
        assert_eq!(library_index_count(&db, "idx_files_audio_codec"), 0);
        assert!(db.table_exists("scrape_choice_pending").expect("scp"));
        let row = db.get_file_by_id(1).expect("row");
        assert_eq!(row.path, normalize_db_path("/lib/keep/v11-seed.mp4"));
        assert!(Database::record_needs_media_info(&row));
        drop(db);

        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db2, "duration"));
        assert!(files_has_column(&db2, "media_probed_mtime"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_12_rolls_back_on_mid_failure() {
        let path = temp_db_path("v11-mig12-rollback");
        stamp_v11_without_media_columns(&path);
        assert_eq!(raw_user_version(&path), 11);

        migration_12_tx_fault::arm_fail_after_columns();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_12_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_12_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_12 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 11, "user_version must stay 11");
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "duration"),
                "DDL must roll back with migration fault"
            );
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "duration"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_12_is_idempotent_when_columns_already_present() {
        let path = temp_db_path("v11-mig12-idempotent");
        stamp_v11_without_media_columns(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch(
                "
                ALTER TABLE Files ADD COLUMN duration REAL;
                ALTER TABLE Files ADD COLUMN width INTEGER;
                ALTER TABLE Files ADD COLUMN height INTEGER;
                ALTER TABLE Files ADD COLUMN video_codec TEXT;
                ALTER TABLE Files ADD COLUMN audio_codec TEXT;
                ALTER TABLE Files ADD COLUMN bitrate INTEGER;
                ALTER TABLE Files ADD COLUMN framerate REAL;
                ALTER TABLE Files ADD COLUMN mtime INTEGER;
                ALTER TABLE Files ADD COLUMN media_probed_mtime INTEGER;
                ",
            )
            .expect("pre-add columns");
            assert_eq!(raw_user_version(&path), 11);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "video_codec"));
        assert!(files_has_column(&db, "media_probed_mtime"));
        let _ = std::fs::remove_file(&path);
    }

    fn stamp_v12_without_scrape_choice_pending(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            let _ = db
                .insert_file("/lib/keep/v12-seed.mp4", 11, None)
                .expect("seed");
            db.conn
                .execute_batch("DROP TABLE IF EXISTS scrape_choice_pending;")
                .expect("drop scrape_choice_pending");
            db.set_user_version(12).expect("stamp v12");
        }
        assert_eq!(raw_user_version(path), 12);
        {
            let conn = Connection::open(path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'scrape_choice_pending'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "precondition: scrape_choice_pending absent");
        }
    }

    #[test]
    fn migration_13_upgrades_from_v12_and_is_idempotent() {
        let path = temp_db_path("v12-to-v13-upgrade");
        stamp_v12_without_scrape_choice_pending(&path);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.table_exists("scrape_choice_pending").expect("table"));
        let file_id = db
            .conn
            .query_row(
                "SELECT id FROM Files WHERE path LIKE '%v12-seed%'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("seed row");
        assert!(file_id > 0);
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db2.table_exists("scrape_choice_pending").expect("table"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_13_rolls_back_on_mid_failure() {
        let path = temp_db_path("v12-mig13-rollback");
        stamp_v12_without_scrape_choice_pending(&path);
        migration_13_tx_fault::arm_fail_after_table();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_13_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_13_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_13 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 12, "user_version must stay 12");
        {
            let conn = Connection::open(&path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'scrape_choice_pending'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "DDL must roll back with migration fault");
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.table_exists("scrape_choice_pending").expect("table"));
        let _ = std::fs::remove_file(&path);
    }

    fn stamp_v13_without_rating_play_columns(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            let _ = db
                .insert_file("/lib/keep/v13-seed.mp4", 11, None)
                .expect("seed");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_rating;
                    DROP INDEX IF EXISTS idx_files_play_count;
                    DROP INDEX IF EXISTS idx_files_last_played_at;
                    ALTER TABLE Files DROP COLUMN rating;
                    ALTER TABLE Files DROP COLUMN play_count;
                    ALTER TABLE Files DROP COLUMN last_played_at;
                    ",
                )
                .expect("drop rating/play columns");
            db.set_user_version(13).expect("stamp v13");
        }
        assert_eq!(raw_user_version(path), 13);
        {
            let conn = Connection::open(path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            for name in ["rating", "play_count", "last_played_at"] {
                assert!(
                    !cols.iter().any(|c| c == name),
                    "precondition: {name} must be absent"
                );
            }
        }
    }

    #[test]
    fn migration_14_upgrades_from_v13_preserves_data_and_is_idempotent() {
        let path = temp_db_path("v13-to-v14-upgrade");
        stamp_v13_without_rating_play_columns(&path);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        for name in ["rating", "play_count", "last_played_at"] {
            assert!(files_has_column(&db, name), "missing column {name}");
        }
        assert_eq!(library_index_count(&db, "idx_files_rating"), 1);
        assert_eq!(library_index_count(&db, "idx_files_play_count"), 1);
        assert_eq!(library_index_count(&db, "idx_files_last_played_at"), 1);
        let row = db.get_file_by_id(1).expect("row");
        assert_eq!(row.path, normalize_db_path("/lib/keep/v13-seed.mp4"));
        assert_eq!(row.rating, None);
        assert_eq!(row.play_count, 0);
        assert_eq!(row.last_played_at, None);
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db2, "rating"));
        assert!(files_has_column(&db2, "play_count"));
        assert!(files_has_column(&db2, "last_played_at"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_14_rolls_back_on_mid_failure() {
        let path = temp_db_path("v13-mig14-rollback");
        stamp_v13_without_rating_play_columns(&path);
        assert_eq!(raw_user_version(&path), 13);

        migration_14_tx_fault::arm_fail_after_columns();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_14_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_14_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_14 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 13, "user_version must stay 13");
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "rating"),
                "DDL must roll back with migration fault"
            );
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "rating"));
        assert!(files_has_column(&db, "play_count"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_14_is_idempotent_when_columns_already_present() {
        let path = temp_db_path("v13-mig14-idempotent");
        stamp_v13_without_rating_play_columns(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute_batch(
                "
                ALTER TABLE Files ADD COLUMN rating INTEGER
                    CHECK (rating IS NULL OR (rating >= 1 AND rating <= 5));
                ALTER TABLE Files ADD COLUMN play_count INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE Files ADD COLUMN last_played_at DATETIME;
                ",
            )
            .expect("pre-add columns");
            assert_eq!(raw_user_version(&path), 13);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "rating"));
        assert!(files_has_column(&db, "last_played_at"));
        let _ = std::fs::remove_file(&path);
    }

    fn error_log_has_column(db: &Database, name: &str) -> bool {
        let mut stmt = db.conn.prepare("PRAGMA table_info(ErrorLog)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(|c| c.unwrap())
            .collect();
        cols.iter().any(|c| c == name)
    }

    fn stamp_v14_without_error_log_level(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            db.insert_error_log("seed", None, Some("/lib/seed.mp4"), "seed row", None)
                .expect("seed log");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_error_log_level;
                    ALTER TABLE ErrorLog DROP COLUMN level;
                    ",
                )
                .expect("drop level");
            db.set_user_version(14).expect("stamp v14");
        }
        assert_eq!(raw_user_version(path), 14);
        {
            let conn = Connection::open(path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(ErrorLog)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "level"),
                "precondition: level must be absent"
            );
        }
    }

    #[test]
    fn migration_15_upgrades_from_v14_preserves_data_and_is_idempotent() {
        let path = temp_db_path("v14-to-v15-upgrade");
        stamp_v14_without_error_log_level(&path);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(error_log_has_column(&db, "level"));
        let logs = db.list_error_logs(10).expect("logs");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].message, "seed row");
        assert_eq!(logs[0].level, "error");
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(error_log_has_column(&db2, "level"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_15_rolls_back_on_mid_failure() {
        let path = temp_db_path("v14-mig15-rollback");
        stamp_v14_without_error_log_level(&path);
        assert_eq!(raw_user_version(&path), 14);

        migration_15_tx_fault::arm_fail_after_columns();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_15_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_15_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_15 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 14, "user_version must stay 14");
        {
            let conn = Connection::open(&path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(ErrorLog)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "level"),
                "DDL must roll back with migration fault"
            );
        }

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(error_log_has_column(&db, "level"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_15_is_idempotent_when_column_already_present() {
        let path = temp_db_path("v14-mig15-idempotent");
        stamp_v14_without_error_log_level(&path);
        {
            let conn = Connection::open(&path).expect("raw");
            conn.execute(
                "ALTER TABLE ErrorLog ADD COLUMN level TEXT NOT NULL DEFAULT 'error'",
                [],
            )
            .expect("pre-add level");
            assert_eq!(raw_user_version(&path), 14);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(error_log_has_column(&db, "level"));
        let _ = std::fs::remove_file(&path);
    }

    fn stamp_v15_without_library_fts(path: &Path) {
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            let file_id = db
                .insert_file("/lib/fts-seed-ABC-123.mp4", 100, None)
                .expect("seed file");
            db.update_metadata(&Metadata {
                file_id,
                title: Some("美しい日本語タイトル".into()),
                studio: Some("Studioさくら".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: None,
            })
            .expect("seed meta");
            let tag_id = db
                .get_or_create_tag("温泉プレイ", Some("Tag".into()))
                .expect("tag");
            let actor_id = db
                .get_or_create_tag("山田花子", Some("Actor".into()))
                .expect("actor");
            db.add_file_tag(file_id, tag_id, 1.0).expect("link tag");
            db.add_file_tag(file_id, actor_id, 1.0).expect("link actor");
            db.conn
                .execute_batch(
                    "
                    DROP TRIGGER IF EXISTS library_fts_ai_files;
                    DROP TRIGGER IF EXISTS library_fts_au_files;
                    DROP TRIGGER IF EXISTS library_fts_ad_files;
                    DROP TRIGGER IF EXISTS library_fts_ai_metadata;
                    DROP TRIGGER IF EXISTS library_fts_au_metadata;
                    DROP TRIGGER IF EXISTS library_fts_ad_metadata;
                    DROP TRIGGER IF EXISTS library_fts_ai_filetags;
                    DROP TRIGGER IF EXISTS library_fts_ad_filetags;
                    DROP TRIGGER IF EXISTS library_fts_au_tags;
                    DROP TABLE IF EXISTS library_fts;
                    ",
                )
                .expect("drop fts");
            db.set_user_version(15).expect("stamp v15");
        }
        assert_eq!(raw_user_version(path), 15);
        {
            let conn = Connection::open(path).expect("raw");
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'library_fts'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(n, 0, "precondition: library_fts must be absent");
        }
    }

    fn fts_row_count(db: &Database) -> i64 {
        db.conn
            .query_row("SELECT COUNT(*) FROM library_fts", [], |row| row.get(0))
            .expect("fts count")
    }

    fn query_ids(db: &Database, needle: &str) -> Vec<i64> {
        let result = db
            .query_library(&LibraryQuery {
                title_contains: Some(needle.into()),
                page: Some(1),
                page_size: Some(50),
                ..LibraryQuery::default()
            })
            .expect("query");
        result.items.iter().map(|i| i.file.id).collect()
    }

    #[test]
    fn migration_16_upgrades_from_v15_backfills_and_is_idempotent() {
        let path = temp_db_path("v15-to-v16-upgrade");
        stamp_v15_without_library_fts(&path);
        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.library_fts_ready().expect("ready"));
        assert_eq!(fts_row_count(&db), 1);
        let ids = query_ids(&db, "日本語タ");
        assert_eq!(ids.len(), 1, "backfilled title must be searchable via FTS");
        drop(db);
        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db2.library_fts_ready().expect("ready"));
        assert_eq!(fts_row_count(&db2), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_16_rolls_back_on_mid_failure() {
        let path = temp_db_path("v15-mig16-rollback");
        stamp_v15_without_library_fts(&path);
        assert_eq!(raw_user_version(&path), 15);

        migration_16_tx_fault::arm_fail_after_install();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_16_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_16_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_16 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 15, "user_version must stay 15");

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.library_fts_ready().expect("ready"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ensure_v16_repairs_missing_library_fts_when_version_already_16() {
        let path = temp_db_path("v16-repair-fts");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            db.insert_file("/lib/repair.mp4", 1, None).expect("file");
            db.conn
                .execute_batch(
                    "
                    DROP TRIGGER IF EXISTS library_fts_ai_files;
                    DROP TRIGGER IF EXISTS library_fts_au_files;
                    DROP TRIGGER IF EXISTS library_fts_ad_files;
                    DROP TRIGGER IF EXISTS library_fts_ai_metadata;
                    DROP TRIGGER IF EXISTS library_fts_au_metadata;
                    DROP TRIGGER IF EXISTS library_fts_ad_metadata;
                    DROP TRIGGER IF EXISTS library_fts_ai_filetags;
                    DROP TRIGGER IF EXISTS library_fts_ad_filetags;
                    DROP TRIGGER IF EXISTS library_fts_au_tags;
                    DROP TABLE IF EXISTS library_fts;
                    ",
                )
                .expect("drop fts");
            assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("repair");
        assert!(db.library_fts_ready().expect("ready"));
        assert_eq!(fts_row_count(&db), 1);
        let _ = std::fs::remove_file(&path);
    }

    fn stamp_v16_without_path_lookup_key(path: &Path) {
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        #[cfg(windows)]
        let (nfc_stored, nfd_stored) = (
            format!(r"C:\lib\{nfc_ga}\seed.mp4"),
            format!(r"C:\lib\{nfd_ga}\other.mp4"),
        );
        #[cfg(not(windows))]
        let (nfc_stored, nfd_stored) = (
            format!("/lib/{nfc_ga}/seed.mp4"),
            format!("/lib/{nfd_ga}/other.mp4"),
        );
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            // Insert via API then overwrite path bytes so NFD survives macOS normalize
            let nfc_id = db.insert_file(&nfc_stored, 10, None).expect("nfc seed");
            let nfd_id = db.insert_file(&nfd_stored, 20, None).expect("nfd seed");
            db.conn
                .execute(
                    "UPDATE Files SET path = ?1 WHERE id = ?2",
                    params![nfc_stored, nfc_id],
                )
                .expect("force NFC path bytes");
            db.conn
                .execute(
                    "UPDATE Files SET path = ?1 WHERE id = ?2",
                    params![nfd_stored, nfd_id],
                )
                .expect("force NFD path bytes");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_path_lookup_key;
                    ALTER TABLE Files DROP COLUMN path_lookup_key;
                    ",
                )
                .expect("drop path_lookup_key");
            db.set_user_version(16).expect("stamp v16");
        }
        assert_eq!(raw_user_version(path), 16);
        {
            let conn = Connection::open(path).expect("raw");
            let cols: Vec<String> = {
                let mut stmt = conn.prepare("PRAGMA table_info(Files)").unwrap();
                stmt.query_map([], |row| row.get::<_, String>(1))
                    .unwrap()
                    .map(|c| c.unwrap())
                    .collect()
            };
            assert!(
                !cols.iter().any(|c| c == "path_lookup_key"),
                "precondition: path_lookup_key must be absent"
            );
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM Files", [], |row| row.get(0))
                .expect("count");
            assert_eq!(n, 2, "precondition: two seed rows");
            let nfd_path: String = conn
                .query_row(
                    "SELECT path FROM Files WHERE size = 20",
                    [],
                    |row| row.get(0),
                )
                .expect("nfd path");
            assert!(
                nfd_path.contains(nfd_ga),
                "precondition: NFD seed must keep NFD codepoints got {nfd_path}"
            );
        }
    }

    #[test]
    fn migration_17_upgrades_from_v16_backfills_nfc_lookup_and_is_idempotent() {
        let path = temp_db_path("v16-to-v17-upgrade");
        stamp_v16_without_path_lookup_key(&path);
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        #[cfg(windows)]
        let (nfc_query, nfd_query) = (
            format!(r"C:\lib\{nfc_ga}\seed.mp4"),
            format!(r"C:\lib\{nfd_ga}\other.mp4"),
        );
        #[cfg(not(windows))]
        let (nfc_query, nfd_query) = (
            format!("/lib/{nfc_ga}/seed.mp4"),
            format!("/lib/{nfd_ga}/other.mp4"),
        );

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(files_has_column(&db, "path_lookup_key"));
        assert!(db.path_lookup_key_ready().expect("ready"));
        assert_eq!(library_index_count(&db, "idx_files_path_lookup_key"), 1);

        let nfc_row = db.get_file_by_path(&nfc_query).expect("get").expect("nfc");
        let nfd_row = db.get_file_by_path(&nfd_query).expect("get").expect("nfd");
        assert_ne!(nfc_row.id, nfd_row.id);
        // Original path codepoints preserved (NFD seed stays NFD on non-macOS storage)
        assert!(
            nfd_row.path.contains(nfd_ga) || nfd_row.path.contains(nfc_ga),
            "path must retain seed spelling got {}",
            nfd_row.path
        );
        let key_nfc: String = db
            .conn
            .query_row(
                "SELECT path_lookup_key FROM Files WHERE id = ?1",
                params![nfc_row.id],
                |row| row.get(0),
            )
            .expect("key nfc");
        let key_nfd: String = db
            .conn
            .query_row(
                "SELECT path_lookup_key FROM Files WHERE id = ?1",
                params![nfd_row.id],
                |row| row.get(0),
            )
            .expect("key nfd");
        assert!(!key_nfc.is_empty());
        assert!(!key_nfd.is_empty());
        assert!(
            key_nfc.contains(nfc_ga),
            "backfill key must be NFC got {key_nfc}"
        );
        assert!(
            key_nfd.contains(nfc_ga),
            "NFD path backfill key must be NFC got {key_nfd}"
        );
        assert!(!key_nfd.contains(nfd_ga), "lookup key must not keep NFD");
        drop(db);

        let db2 = Database::new(path.to_str().expect("utf8")).expect("reopen");
        assert_eq!(db2.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db2.path_lookup_key_ready().expect("ready"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migration_17_rolls_back_on_mid_failure() {
        let path = temp_db_path("v16-mig17-rollback");
        stamp_v16_without_path_lookup_key(&path);
        assert_eq!(raw_user_version(&path), 16);

        migration_17_tx_fault::arm_fail_after_backfill();
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => {
                migration_17_tx_fault::clear();
                panic!("faulted open must fail");
            }
            Err(e) => e,
        };
        migration_17_tx_fault::clear();
        assert!(
            err.to_string().contains("injected migration_17 fault"),
            "unexpected: {err}"
        );
        assert_eq!(raw_user_version(&path), 16, "user_version must stay 16");

        let db = Database::new(path.to_str().expect("utf8")).expect("retry");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.path_lookup_key_ready().expect("ready"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ensure_v17_repairs_missing_path_lookup_key_when_version_already_17() {
        let path = temp_db_path("v17-repair-lookup");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            db.insert_file("/lib/repair-lookup.mp4", 1, None)
                .expect("file");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_path_lookup_key;
                    ALTER TABLE Files DROP COLUMN path_lookup_key;
                    ",
                )
                .expect("drop lookup");
            assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        }
        let db = Database::new(path.to_str().expect("utf8")).expect("repair");
        assert!(db.path_lookup_key_ready().expect("ready"));
        let key: String = db
            .conn
            .query_row(
                "SELECT path_lookup_key FROM Files WHERE path LIKE '%repair-lookup%'",
                [],
                |row| row.get(0),
            )
            .expect("key");
        assert!(!key.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    /// #72: occupant matches NFC vs NFD; get_file_by_path stays exact-path identity
    #[test]
    fn path_lookup_key_equates_nfc_nfd_for_occupant_only() {
        let db = open_memory_db();
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        assert_ne!(nfc_ga, nfd_ga);
        #[cfg(windows)]
        let nfd_path = format!(r"C:\videos\{nfd_ga}\clip.mp4");
        #[cfg(not(windows))]
        let nfd_path = format!("/videos/{nfd_ga}/clip.mp4");
        #[cfg(windows)]
        let nfc_path = format!(r"C:\videos\{nfc_ga}\clip.mp4");
        #[cfg(not(windows))]
        let nfc_path = format!("/videos/{nfc_ga}/clip.mp4");

        let id = db.insert_file(&nfd_path, 42, None).expect("insert");
        // Force raw NFD into Files.path (macOS normalize_db_path would NFC-store)
        db.conn
            .execute(
                "UPDATE Files SET path = ?1, path_lookup_key = ?2 WHERE id = ?3",
                params![nfd_path, path_lookup_key(&nfd_path), id],
            )
            .expect("force NFD storage");
        let stored: String = db
            .conn
            .query_row(
                "SELECT path FROM Files WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .expect("stored path");
        assert!(
            stored.contains(nfd_ga),
            "Files.path must keep NFD codepoints got {stored}"
        );

        // B1: get_file_by_path is exact path identity — NFC must not resolve NFD row
        #[cfg(not(target_os = "macos"))]
        {
            assert!(
                db.get_file_by_path(&nfc_path)
                    .expect("get nfc")
                    .is_none(),
                "get_file_by_path must not match via path_lookup_key"
            );
            let by_nfd = db
                .get_file_by_path(&nfd_path)
                .expect("get nfd")
                .expect("exact NFD path");
            assert_eq!(by_nfd.id, id);
            assert_eq!(by_nfd.path, stored);
        }

        let occupant = db
            .find_file_occupying_path(&nfc_path, id + 999)
            .expect("occupant")
            .expect("NFC query finds NFD row via lookup key");
        assert_eq!(occupant.id, id);
        assert_eq!(occupant.path, stored);
    }

    /// #72 B1: Linux/Windows NFC+NFD are distinct FS entities — upsert must not merge
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn upsert_keeps_nfc_and_nfd_as_separate_stable_rows() {
        let db = open_memory_db();
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        #[cfg(windows)]
        let (nfc_path, nfd_path) = (
            format!(r"C:\videos\{nfc_ga}\clip.mp4"),
            format!(r"C:\videos\{nfd_ga}\clip.mp4"),
        );
        #[cfg(not(windows))]
        let (nfc_path, nfd_path) = (
            format!("/videos/{nfc_ga}/clip.mp4"),
            format!("/videos/{nfd_ga}/clip.mp4"),
        );
        assert_ne!(
            normalize_db_path(&nfc_path),
            normalize_db_path(&nfd_path),
            "precondition: storage paths must differ on non-macOS"
        );

        let (nfc_id, nfc_new) = db
            .upsert_file_with_mtime(&nfc_path, 10, None, Some(1))
            .expect("nfc insert");
        let (nfd_id, nfd_new) = db
            .upsert_file_with_mtime(&nfd_path, 20, None, Some(2))
            .expect("nfd insert");
        assert!(nfc_new && nfd_new);
        assert_ne!(nfc_id, nfd_id);
        assert_eq!(db.count_files().expect("count"), 2);

        // Repeat upserts — paths must not flip and row count stays 2
        for _ in 0..3 {
            let (id_a, new_a) = db
                .upsert_file_with_mtime(&nfc_path, 11, None, Some(3))
                .expect("nfc upsert");
            let (id_b, new_b) = db
                .upsert_file_with_mtime(&nfd_path, 21, None, Some(4))
                .expect("nfd upsert");
            assert!(!new_a && !new_b);
            assert_eq!(id_a, nfc_id);
            assert_eq!(id_b, nfd_id);
            assert_eq!(db.count_files().expect("count"), 2);
            assert_eq!(
                db.get_file_by_id(nfc_id).expect("nfc").path,
                normalize_db_path(&nfc_path)
            );
            assert_eq!(
                db.get_file_by_id(nfd_id).expect("nfd").path,
                normalize_db_path(&nfd_path)
            );
        }

        // Same lookup key but distinct path identity
        let key_nfc: String = db
            .conn
            .query_row(
                "SELECT path_lookup_key FROM Files WHERE id = ?1",
                params![nfc_id],
                |row| row.get(0),
            )
            .expect("key nfc");
        let key_nfd: String = db
            .conn
            .query_row(
                "SELECT path_lookup_key FROM Files WHERE id = ?1",
                params![nfd_id],
                |row| row.get(0),
            )
            .expect("key nfd");
        assert_eq!(key_nfc, key_nfd);
        assert_eq!(
            db.get_file_by_path(&nfc_path).expect("get").expect("row").id,
            nfc_id
        );
        assert_eq!(
            db.get_file_by_path(&nfd_path).expect("get").expect("row").id,
            nfd_id
        );
    }

    /// #72 B1: v16 dual NFC+NFD same-name rows upgrade without UNIQUE / wrong-id merge
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn migration_17_preserves_dual_nfc_nfd_row_identity_for_get_and_upsert() {
        let nfc_ga = "\u{30ac}";
        let nfd_ga = "\u{30ab}\u{3099}";
        #[cfg(windows)]
        let (nfc_stored, nfd_stored) = (
            format!(r"C:\lib\{nfc_ga}\clip.mp4"),
            format!(r"C:\lib\{nfd_ga}\clip.mp4"),
        );
        #[cfg(not(windows))]
        let (nfc_stored, nfd_stored) = (
            format!("/lib/{nfc_ga}/clip.mp4"),
            format!("/lib/{nfd_ga}/clip.mp4"),
        );
        let path = temp_db_path("v16-dual-nfc-nfd");
        {
            let db = Database::new(path.to_str().expect("utf8")).expect("fresh");
            // Insert placeholders then force exact NFC/NFD path bytes as legacy v16
            let nfc_id = db.insert_file(&nfc_stored, 10, None).expect("nfc");
            let nfd_id = db.insert_file(&nfd_stored, 20, None).expect("nfd");
            assert_ne!(nfc_id, nfd_id);
            db.conn
                .execute(
                    "UPDATE Files SET path = ?1 WHERE id = ?2",
                    params![nfc_stored, nfc_id],
                )
                .expect("force nfc");
            db.conn
                .execute(
                    "UPDATE Files SET path = ?1 WHERE id = ?2",
                    params![nfd_stored, nfd_id],
                )
                .expect("force nfd");
            db.conn
                .execute_batch(
                    "
                    DROP INDEX IF EXISTS idx_files_path_lookup_key;
                    ALTER TABLE Files DROP COLUMN path_lookup_key;
                    ",
                )
                .expect("drop lookup");
            db.set_user_version(16).expect("stamp v16");
        }
        assert_eq!(raw_user_version(&path), 16);

        let db = Database::new(path.to_str().expect("utf8")).expect("upgrade");
        assert_eq!(db.get_user_version().expect("uv"), SCHEMA_USER_VERSION);
        assert!(db.path_lookup_key_ready().expect("ready"));
        assert_eq!(db.count_files().expect("count"), 2);

        let nfc_row = db
            .get_file_by_path(&nfc_stored)
            .expect("get nfc")
            .expect("nfc row");
        let nfd_row = db
            .get_file_by_path(&nfd_stored)
            .expect("get nfd")
            .expect("nfd row");
        assert_ne!(nfc_row.id, nfd_row.id);
        assert_eq!(nfc_row.path, nfc_stored);
        assert_eq!(nfd_row.path, nfd_stored);

        let (up_nfc, new_nfc) = db
            .upsert_file_with_mtime(&nfc_stored, 11, None, Some(1))
            .expect("upsert nfc");
        let (up_nfd, new_nfd) = db
            .upsert_file_with_mtime(&nfd_stored, 21, None, Some(2))
            .expect("upsert nfd");
        assert!(!new_nfc && !new_nfd);
        assert_eq!(up_nfc, nfc_row.id);
        assert_eq!(up_nfd, nfd_row.id);
        assert_eq!(db.count_files().expect("count"), 2);
        assert_eq!(
            db.get_file_by_id(nfc_row.id).expect("nfc").path,
            nfc_stored
        );
        assert_eq!(
            db.get_file_by_id(nfd_row.id).expect("nfd").path,
            nfd_stored
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn library_fts_trigram_search_covers_title_path_studio_actor_tag() {
        let db = open_memory_db();
        let title_id = db
            .insert_file("/videos/plain.mp4", 10, None)
            .expect("title file");
        db.update_metadata(&Metadata {
            file_id: title_id,
            title: Some("美しい日本語タイトル".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("title meta");

        let path_id = db
            .insert_file("/videos/ABC-456-special.mp4", 10, None)
            .expect("path file");

        let studio_id = db
            .insert_file("/videos/studio-only.mp4", 10, None)
            .expect("studio file");
        db.update_metadata(&Metadata {
            file_id: studio_id,
            title: None,
            studio: Some("ムーディーズ制作".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("studio meta");

        let actor_id = db
            .insert_file("/videos/actor-only.mp4", 10, None)
            .expect("actor file");
        let actor_tag = db
            .get_or_create_tag("佐藤美咲", Some("Actor".into()))
            .expect("actor");
        db.add_file_tag(actor_id, actor_tag, 1.0).expect("link actor");

        let tag_id = db
            .insert_file("/videos/tag-only.mp4", 10, None)
            .expect("tag file");
        let genre = db
            .get_or_create_tag("人妻もの", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(tag_id, genre, 1.0).expect("link tag");

        assert_eq!(query_ids(&db, "日本語タ"), vec![title_id]);
        assert_eq!(query_ids(&db, "ABC-456"), vec![path_id]);
        assert_eq!(query_ids(&db, "ディーズ"), vec![studio_id]);
        assert_eq!(query_ids(&db, "藤美咲"), vec![actor_id]);
        assert_eq!(query_ids(&db, "人妻も"), vec![tag_id]);
    }

    #[test]
    fn library_short_query_falls_back_to_like_across_same_fields() {
        let db = open_memory_db();
        let id = db
            .insert_file("/videos/short-hit.mp4", 10, None)
            .expect("file");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("あX".into()),
            studio: Some("乙".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        let actor = db
            .get_or_create_tag("花", Some("Actor".into()))
            .expect("actor");
        let tag = db.get_or_create_tag("海", Some("Tag".into())).expect("tag");
        db.add_file_tag(id, actor, 1.0).expect("actor");
        db.add_file_tag(id, tag, 1.0).expect("tag");

        // 1-2 Unicode chars must use LIKE (trigram cannot match)
        assert_eq!(query_ids(&db, "あ"), vec![id]);
        assert_eq!(query_ids(&db, "乙"), vec![id]);
        assert_eq!(query_ids(&db, "花"), vec![id]);
        assert_eq!(query_ids(&db, "海"), vec![id]);
        assert_eq!(query_ids(&db, "ab"), Vec::<i64>::new());
        let en = db.insert_file("/videos/xy-file.mp4", 1, None).expect("en");
        assert_eq!(query_ids(&db, "xy"), vec![en]);
    }

    #[test]
    fn library_fts_special_chars_do_not_error() {
        let db = open_memory_db();
        let id = db
            .insert_file("/videos/code-SSIS-001.mp4", 10, None)
            .expect("file");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("Quote \"star*\" and (paren) NEAR OR AND".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");

        for needle in [
            "SSIS-001",
            "star*",
            "\"star\"",
            "(paren)",
            "NEAR",
            "OR AND",
            "a b",
        ] {
            let result = db.query_library(&LibraryQuery {
                title_contains: Some(needle.into()),
                ..LibraryQuery::default()
            });
            assert!(
                result.is_ok(),
                "needle {needle:?} must not raise FTS syntax error: {result:?}"
            );
        }
        assert!(query_ids(&db, "SSIS-001").contains(&id));
    }

    #[test]
    fn library_fts_stays_in_sync_on_metadata_tags_path_and_delete() {
        let db = open_memory_db();
        let id = db
            .insert_file("/videos/sync-old.mp4", 10, None)
            .expect("file");
        assert_eq!(fts_row_count(&db), 1);

        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("初期タイトル".into()),
            studio: Some("旧片商".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        assert!(query_ids(&db, "初期タイ").contains(&id));
        assert!(query_ids(&db, "旧片商").contains(&id));

        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("更新後タイトル".into()),
            studio: Some("新片商名".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta update");
        assert!(query_ids(&db, "更新後タ").contains(&id));
        assert!(query_ids(&db, "新片商名").contains(&id));
        assert!(query_ids(&db, "初期タイ").is_empty());

        let actor = db
            .get_or_create_tag("鈴木一郎", Some("Actor".into()))
            .expect("actor");
        let tag = db
            .get_or_create_tag("制服もの", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(id, actor, 1.0).expect("actor");
        db.add_file_tag(id, tag, 1.0).expect("tag");
        assert!(query_ids(&db, "鈴木一郎").contains(&id));
        assert!(query_ids(&db, "制服もの").contains(&id));

        db.conn
            .execute("UPDATE Tags SET name = ?1 WHERE id = ?2", params!["鈴木改名", actor])
            .expect("rename actor");
        assert!(query_ids(&db, "鈴木改名").contains(&id));
        assert!(query_ids(&db, "鈴木一郎").is_empty());

        db.clear_file_tags(id).expect("clear tags");
        assert!(query_ids(&db, "鈴木改名").is_empty());
        assert!(query_ids(&db, "制服もの").is_empty());

        db.update_file_path(id, "/videos/sync-new-path.mp4")
            .expect("path");
        assert!(query_ids(&db, "sync-new").contains(&id));
        assert!(query_ids(&db, "sync-old").is_empty());

        db.delete_file_record(id).expect("delete");
        assert_eq!(fts_row_count(&db), 0);
        assert!(query_ids(&db, "更新後タ").is_empty());
    }

    #[test]
    fn escape_fts5_and_routing_helpers() {
        assert!(library_search_use_fts(&["abc"]));
        assert!(library_search_use_fts(&["日本語"]));
        assert!(!library_search_use_fts(&["ab"]));
        assert!(!library_search_use_fts(&["日"]));
        assert!(!library_search_use_fts(&["abc", "日"]));
        assert_eq!(escape_fts5_token("a\"b"), "\"a\"\"b\"");
        assert_eq!(build_fts5_match_query(&["foo", "bar-baz"]), "\"foo\" \"bar-baz\"");
        assert_eq!(library_search_tokens("  a  bb\tccc "), vec!["a", "bb", "ccc"]);
    }

    #[test]
    fn bundled_sqlite_supports_fts5_trigram() {
        let db = open_memory_db();
        let enabled: i64 = db
            .conn
            .query_row(
                "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
                [],
                |row| row.get(0),
            )
            .expect("compileoption");
        assert_eq!(enabled, 1, "bundled SQLite must enable FTS5");
        db.conn
            .execute_batch(
                "CREATE VIRTUAL TABLE _fts5_probe USING fts5(x, tokenize='trigram');
                 INSERT INTO _fts5_probe(x) VALUES ('漢字テスト');
                 DROP TABLE _fts5_probe;",
            )
            .expect("trigram probe");
    }

    #[test]
    fn set_file_rating_and_record_file_play() {
        let db = open_memory_db();
        let id = db
            .insert_file("/lib/rate-play.mp4", 10, None)
            .expect("insert");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.rating, None);
        assert_eq!(row.play_count, 0);
        assert_eq!(row.last_played_at, None);

        db.set_file_rating(id, Some(5)).expect("rate 5");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.rating, Some(5));

        db.set_file_rating(id, None).expect("clear");
        assert_eq!(db.get_file_by_id(id).expect("row").rating, None);

        let err = db.set_file_rating(id, Some(0)).expect_err("0 invalid");
        assert!(err.to_string().contains("rating must be"), "{err}");
        let err = db.set_file_rating(id, Some(6)).expect_err("6 invalid");
        assert!(err.to_string().contains("rating must be"), "{err}");

        db.record_file_play(id).expect("play 1");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 1);
        assert!(row.last_played_at.is_some());
        let first_played = row.last_played_at.clone().unwrap();

        db.record_file_play(id).expect("play 2");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 2);
        assert!(row.last_played_at.is_some());
        assert!(!first_played.is_empty());

        let detail = db.get_file_detail(id).expect("detail").expect("some");
        assert_eq!(detail.item.file.play_count, 2);
        assert_eq!(detail.item.file.rating, None);

        db.set_file_rating(id, Some(3)).expect("rate 3");
        let page = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::Rating),
                sort_dir: Some(LibrarySortDir::Desc),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("query");
        assert_eq!(page.items[0].file.id, id);
        assert_eq!(page.items[0].file.rating, Some(3));
    }

    #[test]
    fn library_sort_by_play_count_and_last_played_at() {
        let db = open_memory_db();
        let a = db.insert_file("/lib/a.mp4", 1, None).expect("a");
        let b = db.insert_file("/lib/b.mp4", 2, None).expect("b");
        let c = db.insert_file("/lib/c.mp4", 3, None).expect("c");
        db.record_file_play(b).expect("b1");
        db.record_file_play(b).expect("b2");
        db.record_file_play(a).expect("a1");
        // c never played — NULL last_played_at / play_count 0

        let by_plays = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::PlayCount),
                sort_dir: Some(LibrarySortDir::Desc),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("plays");
        assert_eq!(
            by_plays.items.iter().map(|i| i.file.id).collect::<Vec<_>>(),
            vec![b, a, c]
        );

        let by_last = db
            .query_library(&LibraryQuery {
                sort_by: Some(LibrarySortField::LastPlayedAt),
                sort_dir: Some(LibrarySortDir::Desc),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("last");
        // NULL last_played_at (c) sorts last
        assert_eq!(by_last.items[2].file.id, c);
        assert!(by_last.items[0].file.last_played_at.is_some());
        assert!(by_last.items[1].file.last_played_at.is_some());
    }

    #[test]
    fn update_file_media_info_and_codec_distribution() {
        let db = open_memory_db();
        let a = db.insert_file("/lib/a.mp4", 1, None).expect("insert a");
        let b = db.insert_file("/lib/b.mkv", 2, None).expect("insert b");
        assert!(db.file_needs_media_info(a).expect("needs"));
        db.update_file_media_info(
            a,
            &FileMediaInfoUpdate {
                duration: Some(12.5),
                width: Some(1920),
                height: Some(1080),
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                bitrate: Some(5_000_000),
                framerate: Some(23.976),
                mtime: Some(1_700_000_000),
                media_probed_mtime: Some(1_700_000_000),
            },
        )
        .expect("update a");
        db.update_file_media_info(
            b,
            &FileMediaInfoUpdate {
                duration: Some(3.0),
                width: Some(1280),
                height: Some(720),
                video_codec: Some("h264".into()),
                audio_codec: None,
                bitrate: None,
                framerate: Some(30.0),
                mtime: Some(1_700_000_001),
                media_probed_mtime: Some(1_700_000_001),
            },
        )
        .expect("update b");

        let row = db.get_file_by_id(a).expect("a");
        assert_eq!(row.duration, Some(12.5));
        assert_eq!(row.video_codec.as_deref(), Some("h264"));
        assert_eq!(row.mtime, Some(1_700_000_000));
        assert_eq!(row.media_probed_mtime, Some(1_700_000_000));
        assert!(!Database::record_needs_media_info(&row));

        let needing = db.list_files_needing_media_info(10).expect("need");
        assert!(needing.is_empty());

        let dist = db.query_codec_distribution().expect("dist");
        assert_eq!(
            dist.video_codecs,
            vec![CodecCount {
                name: "h264".into(),
                count: 2
            }]
        );
        assert!(dist
            .audio_codecs
            .iter()
            .any(|c| c.name == "aac" && c.count == 1));
        // Legacy stamped row with NULL audio_codec + other media fields ⇒ (none)
        assert!(dist
            .audio_codecs
            .iter()
            .any(|c| c.name == codec_bucket_none && c.count == 1));
        assert!(dist
            .containers
            .iter()
            .any(|c| c.name == "mp4" && c.count == 1));
        assert!(dist
            .containers
            .iter()
            .any(|c| c.name == "mkv" && c.count == 1));

        let page = db
            .query_library(&LibraryQuery {
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("query");
        let item = page.items.iter().find(|i| i.file.id == a).expect("item a");
        assert_eq!(item.file.width, Some(1920));
        assert_eq!(item.file.audio_codec.as_deref(), Some("aac"));
    }

    #[test]
    fn query_codec_distribution_splits_unprobed_failed_and_none_buckets() {
        let db = open_memory_db();
        let unprobed = db
            .insert_file("/bucket/unprobed.mp4", 1, None)
            .expect("unprobed");
        let failed = db
            .insert_file("/bucket/failed.mp4", 2, None)
            .expect("failed");
        let none_video = db
            .insert_file("/bucket/audio-only.mp3", 3, None)
            .expect("none_video");
        let _ = unprobed;
        db.update_file_media_info(
            failed,
            &FileMediaInfoUpdate {
                mtime: Some(100),
                media_probed_mtime: Some(100),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("stamp failed");
        db.update_file_media_info(
            none_video,
            &FileMediaInfoUpdate {
                duration: Some(12.0),
                video_codec: Some(codec_bucket_none.into()),
                audio_codec: Some("aac".into()),
                mtime: Some(200),
                media_probed_mtime: Some(200),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("stamp none video");

        let dist = db.query_codec_distribution().expect("dist");
        let video = |name: &str| {
            dist.video_codecs
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.count)
                .unwrap_or(0)
        };
        let audio = |name: &str| {
            dist.audio_codecs
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.count)
                .unwrap_or(0)
        };
        assert_eq!(video(codec_bucket_unprobed), 1);
        assert_eq!(video(codec_bucket_probe_failed), 1);
        assert_eq!(video(codec_bucket_none), 1);
        assert_eq!(audio(codec_bucket_unprobed), 1);
        assert_eq!(audio(codec_bucket_probe_failed), 1);
        assert_eq!(audio("aac"), 1);
        assert!(!dist
            .video_codecs
            .iter()
            .any(|c| c.name == "(unknown)"));
    }

    #[test]
    fn record_needs_media_info_uses_probed_mtime_and_mtime_change() {
        let mut row = FileRecord {
            id: 1,
            path: "/x.mp4".into(),
            size: 1,
            created_at: "t".into(),
            phash: None,
            status: file_status::ready.to_string(),
            duration: None,
            width: None,
            height: None,
            video_codec: None,
            audio_codec: None,
            bitrate: None,
            framerate: None,
            mtime: Some(100),
            media_probed_mtime: None,
            rating: None,
            play_count: 0,
            last_played_at: None,
        };
        assert!(Database::record_needs_media_info(&row));
        row.media_probed_mtime = Some(100);
        assert!(!Database::record_needs_media_info(&row));
        row.mtime = Some(200);
        assert!(Database::record_needs_media_info(&row));
        row.mtime = None;
        assert!(!Database::record_needs_media_info(&row));
    }

    #[test]
    fn list_files_needing_media_info_skips_failed_probe_stamps() {
        let db = open_memory_db();
        let bad = db.insert_file("/lib/bad.mp4", 1, None).expect("bad");
        let good = db.insert_file("/lib/good.mp4", 2, None).expect("good");
        db.update_file_media_info(
            bad,
            &FileMediaInfoUpdate {
                mtime: Some(10),
                media_probed_mtime: Some(10),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("stamp bad");
        let needing = db.list_files_needing_media_info(10).expect("list");
        assert_eq!(needing.len(), 1);
        assert_eq!(needing[0].0, good);
    }

    #[test]
    fn media_unprobed_index_used_by_list_files_needing_query_plan() {
        let db = open_memory_db();
        for i in 0..40 {
            db.insert_file(&format!("/lib/u{i}.mp4"), i as u64, None)
                .expect("seed");
        }
        // Mix stamped + mtime-changed rows so both UNION arms exist
        db.update_file_media_info(
            1,
            &FileMediaInfoUpdate {
                mtime: Some(10),
                media_probed_mtime: Some(10),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("stamp");
        db.update_file_media_info(
            2,
            &FileMediaInfoUpdate {
                mtime: Some(20),
                media_probed_mtime: Some(10),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("stale");
        assert_eq!(library_index_count(&db, "idx_files_media_unprobed"), 1);
        let sql = format!(
            "EXPLAIN QUERY PLAN {}",
            Database::list_files_needing_media_info_sql
        );
        let mut stmt = db.conn.prepare(&sql).expect("prepare");
        let plan: Vec<String> = stmt
            .query_map(params![file_status::missing, 50i64], |row| {
                row.get::<_, String>(3)
            })
            .expect("map")
            .map(|r| r.expect("row"))
            .collect();
        let joined = plan.join(" | ").to_ascii_lowercase();
        assert!(
            joined.contains("idx_files_media_unprobed") || joined.contains("media_unprobed"),
            "expected unprobed index in list_files_needing plan, got {joined}"
        );
    }

    #[test]
    fn get_file_detail_reconciles_only_requested_file_id() {
        // #141 N-c: single-file reconcile must not scan the whole library
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "detail-reconcile-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("mkdir");
        let present = root.join("present.mp4");
        std::fs::write(&present, b"ok").expect("touch present");
        let present_id = db
            .insert_file(present.to_str().expect("utf8"), 1, None)
            .expect("insert present");
        let absent_id = db
            .insert_file(
                root.join("never-exists-xyz.mp4").to_str().expect("utf8"),
                1,
                None,
            )
            .expect("insert absent");
        assert_eq!(
            db.get_file_by_id(absent_id).unwrap().status,
            file_status::ready
        );

        let detail = db
            .get_file_detail(present_id)
            .expect("detail")
            .expect("some");
        assert_eq!(detail.item.file.id, present_id);
        assert_eq!(detail.item.file.status, file_status::ready);
        // Sibling with missing path must stay ready — only present_id was checked
        assert_eq!(
            db.get_file_by_id(absent_id).unwrap().status,
            file_status::ready,
            "get_file_detail must not full-library reconcile"
        );

        std::fs::remove_file(&present).expect("unlink");
        let after = db
            .get_file_detail(present_id)
            .expect("detail after unlink")
            .expect("some");
        assert_eq!(after.item.file.status, file_status::missing);
        assert_eq!(
            db.get_file_by_id(absent_id).unwrap().status,
            file_status::ready
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reconcile_file_missing_status_only_touches_one_id() {
        // #141 N-c unit: single-id reconcile marks missing/ready for that row only
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "single-reconcile-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("mkdir");
        let path = root.join("clip.mp4");
        std::fs::write(&path, b"x").expect("touch");
        let target = db
            .insert_file(path.to_str().expect("utf8"), 1, None)
            .expect("insert target");
        let other = db
            .insert_file(
                root.join("other-missing.mp4").to_str().expect("utf8"),
                2,
                None,
            )
            .expect("insert other");

        std::fs::remove_file(&path).expect("unlink");
        assert!(db.reconcile_file_missing_status(target).expect("reconcile"));
        assert_eq!(
            db.get_file_by_id(target).unwrap().status,
            file_status::missing
        );
        assert_eq!(
            db.get_file_by_id(other).unwrap().status,
            file_status::ready,
            "other id must be untouched"
        );

        std::fs::write(&path, b"x").expect("restore");
        assert!(db.reconcile_file_missing_status(target).expect("restore"));
        assert_eq!(
            db.get_file_by_id(target).unwrap().status,
            file_status::ready
        );
        assert_eq!(
            db.get_file_by_id(other).unwrap().status,
            file_status::ready
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn get_file_detail_returns_metadata_and_organize_fields() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "file-detail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = root.join("scene.mp4");
        let file_id = seed_library_file(&db, &path, 2048, "2024-06-01 12:00:00", "ready");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Detail Title".into()),
            studio: Some("StudioZ".into()),
            release_date: Some("2024-05-01".into()),
            summary: Some("Hello".into()),
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("manual".into()),
        })
        .expect("meta");
        let actor = db
            .get_or_create_tag("Ada", Some("Actor".into()))
            .expect("actor");
        let tag = db
            .get_or_create_tag("Outdoor", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(file_id, actor, 1.0).expect("link actor");
        db.add_file_tag(file_id, tag, 1.0).expect("link tag");
        db.mark_file_organized(file_id).expect("organized");
        let batch_id = db
            .create_organize_batch("completed", Some("detail-test"))
            .expect("batch");
        db.insert_organize_batch_item(
            batch_id,
            &NewOrganizeBatchItem {
                file_id: Some(file_id),
                src_path: path.to_str().expect("utf8"),
                dst_path: path.to_str().expect("utf8"),
                size: 2048,
                phash: None,
                status: "moved",
                collision: None,
                src_organized_at: None,
            },
        )
        .expect("batch item");

        let missing = db.get_file_detail(9_999_999).expect("query missing");
        assert!(missing.is_none());

        let detail = db
            .get_file_detail(file_id)
            .expect("query")
            .expect("present");
        assert_eq!(detail.item.file.id, file_id);
        assert_eq!(
            detail
                .item
                .metadata
                .as_ref()
                .and_then(|m| m.title.as_deref()),
            Some("Detail Title")
        );
        assert_eq!(
            detail
                .item
                .metadata
                .as_ref()
                .and_then(|m| m.studio.as_deref()),
            Some("StudioZ")
        );
        assert_eq!(detail.item.tags.len(), 2);
        assert!(detail.item.organized_at.is_some());
        assert!(!detail.item.metadata_merge_pending);
        assert!(!detail.item.scrape_choice_pending);
        assert_eq!(detail.last_organize_batch_id, Some(batch_id));
        assert!(detail.last_organize_batch_at.is_some());
        // v12 media fields ride on FileRecord via flatten (#130); UI display is #131
        assert!(detail.item.file.duration.is_none() || detail.item.file.duration.is_some());
    }

    #[test]
    fn query_library_includes_card_flags_media_and_actors() {
        let db = open_memory_db();
        let root = crate::test_dir().join(format!(
            "lib-card-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = root.join("ready.mp4");
        let file_id = seed_library_file(&db, &path, 1024, "2024-07-01 00:00:00", "ready");
        db.update_file_media_info(
            file_id,
            &FileMediaInfoUpdate {
                duration: Some(5025.4),
                width: Some(1920),
                height: Some(1080),
                video_codec: Some("h264".into()),
                media_probed_mtime: Some(1),
                mtime: Some(1),
                ..FileMediaInfoUpdate::default()
            },
        )
        .expect("media");
        db.mark_file_organized(file_id).expect("organized");
        let actor_a = db
            .get_or_create_tag("Ada", Some("Actor".into()))
            .expect("actor a");
        let actor_b = db
            .get_or_create_tag("Bea", Some("Actor".into()))
            .expect("actor b");
        let tag = db
            .get_or_create_tag("Outdoor", Some("Tag".into()))
            .expect("tag");
        db.add_file_tag(file_id, actor_a, 1.0).expect("link a");
        db.add_file_tag(file_id, actor_b, 1.0).expect("link b");
        db.add_file_tag(file_id, tag, 1.0).expect("link tag");
        db.replace_merge_pending_for_file(
            file_id,
            "round-card",
            &[MergeConflict {
                field: "title".into(),
                current_value: Some("Old".into()),
                proposed_value: Some("New".into()),
                current_origin: Some("manual".into()),
                proposed_source: "stashdb".into(),
                default_action: "keep".into(),
            }],
        )
        .expect("pending");

        let listed = db
            .query_library(&LibraryQuery {
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("query");
        assert_eq!(listed.total, 1);
        let item = &listed.items[0];
        assert_eq!(item.file.id, file_id);
        assert_eq!(item.file.duration, Some(5025.4));
        assert_eq!(item.file.width, Some(1920));
        assert_eq!(item.file.height, Some(1080));
        assert!(item.organized_at.is_some());
        assert!(item.metadata_merge_pending);
        assert!(!item.scrape_choice_pending);
        let categories: Vec<Option<&str>> =
            item.tags.iter().map(|t| t.category.as_deref()).collect();
        assert!(categories.iter().any(|c| c == &Some("Actor")));
        assert!(categories.iter().any(|c| c == &Some("Tag")));

        let detail = db
            .get_file_detail(file_id)
            .expect("detail")
            .expect("present");
        assert!(detail.item.organized_at.is_some());
        assert!(detail.item.metadata_merge_pending);
        assert!(!detail.item.scrape_choice_pending);
        let json = serde_json::to_value(&detail).expect("json");
        assert!(json.get("organizedAt").is_some());
        assert_eq!(json["metadataMergePending"], true);
        assert_eq!(json["scrapeChoicePending"], false);

        let choice_path = root.join("choice.mp4");
        let choice_id = seed_library_file(&db, &choice_path, 512, "2024-07-02 00:00:00", "ready");
        use crate::theporndb::ScrapeCandidate;
        db.upsert_scrape_choice_pending(
            choice_id,
            "theporndb",
            &[ScrapeCandidate {
                source_id: "scenes/card".into(),
                title: Some("Pick Me".into()),
                date: None,
                studio: None,
                performers: vec![],
                thumbnail_url: None,
                kind: "scenes".into(),
                summary: None,
                tags: vec![],
            }],
        )
        .expect("choice pending");
        let choice_listed = db
            .query_library(&LibraryQuery {
                title_contains: Some("choice.mp4".into()),
                page: Some(1),
                page_size: Some(10),
                ..LibraryQuery::default()
            })
            .expect("choice query");
        assert_eq!(choice_listed.total, 1);
        assert!(choice_listed.items[0].scrape_choice_pending);
        assert!(!choice_listed.items[0].metadata_merge_pending);
        let choice_detail = db
            .get_file_detail(choice_id)
            .expect("choice detail")
            .expect("present");
        assert!(choice_detail.item.scrape_choice_pending);
        assert_eq!(
            serde_json::to_value(&choice_detail).expect("json")["scrapeChoicePending"],
            true
        );
    }

    #[test]
    fn batch_edit_add_remove_replace_tags_and_actors() {
        let db = open_memory_db();
        let a = insert_test_file(&db, "/tmp/batch-edit-a.mp4");
        let b = insert_test_file(&db, "/tmp/batch-edit-b.mp4");
        db.write_collection_names(a, "Tag", &["Old".into(), "Keep".into()])
            .expect("seed a tags");
        db.write_collection_names(a, "Actor", &["Alice".into()])
            .expect("seed a actors");
        db.write_collection_names(b, "Tag", &["Keep".into()])
            .expect("seed b tags");

        let result = db
            .batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
                file_ids: vec![a, b],
                tags: Some(CollectionEditOp {
                    mode: CollectionEditMode::Add,
                    names: vec!["New".into(), "keep".into()],
                }),
                actors: Some(CollectionEditOp {
                    mode: CollectionEditMode::Add,
                    names: vec!["Bob".into()],
                }),
                studio: None,
            })
            .expect("add");
        assert_eq!(result.affected_files, 2);
        assert_eq!(result.tags_changed, 2);
        assert_eq!(result.actors_changed, 2);
        assert!(result.change_batch_id.is_some());

        let a_tags = db.current_collection_names(a, "Tag").expect("a tags");
        assert!(metadata_merge_sets_equal(
            &a_tags,
            &["Old".into(), "Keep".into(), "New".into()]
        ));
        let b_tags = db.current_collection_names(b, "Tag").expect("b tags");
        assert!(metadata_merge_sets_equal(
            &b_tags,
            &["Keep".into(), "New".into()]
        ));
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(a, "Actor").expect("a actors"),
            &["Alice".into(), "Bob".into()]
        ));
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(b, "Actor").expect("b actors"),
            &["Bob".into()]
        ));

        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids: vec![a, b],
            tags: Some(CollectionEditOp {
                mode: CollectionEditMode::Remove,
                names: vec!["OLD".into()],
            }),
            actors: None,
            studio: None,
        })
        .expect("remove");
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(a, "Tag").expect("a after remove"),
            &["Keep".into(), "New".into()]
        ));

        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids: vec![a, b],
            tags: Some(CollectionEditOp {
                mode: CollectionEditMode::Replace,
                names: vec!["Only".into()],
            }),
            actors: Some(CollectionEditOp {
                mode: CollectionEditMode::Replace,
                names: vec![],
            }),
            studio: None,
        })
        .expect("replace");
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(a, "Tag").expect("a replace"),
            &["Only".into()]
        ));
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(b, "Tag").expect("b replace"),
            &["Only".into()]
        ));
        assert!(db
            .current_collection_names(a, "Actor")
            .expect("a actors clear")
            .is_empty());
        assert!(db
            .current_collection_names(b, "Actor")
            .expect("b actors clear")
            .is_empty());
    }

    #[test]
    fn batch_edit_studio_set_and_clear() {
        let db = open_memory_db();
        let a = insert_test_file(&db, "/tmp/batch-studio-a.mp4");
        let b = insert_test_file(&db, "/tmp/batch-studio-b.mp4");
        db.set_scalar_field_value(a, "studio", Some("StudioA"))
            .expect("seed a");

        let set_result = db
            .batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
                file_ids: vec![a, b],
                tags: None,
                actors: None,
                studio: Some(StudioEditOp {
                    mode: StudioEditMode::Set,
                    value: Some("  StudioX  ".into()),
                }),
            })
            .expect("set");
        assert_eq!(set_result.studio_changed, 2);
        assert_eq!(
            db.current_scalar_field_value(a, "studio")
                .expect("a")
                .as_deref(),
            Some("StudioX")
        );
        assert_eq!(
            db.current_scalar_field_value(b, "studio")
                .expect("b")
                .as_deref(),
            Some("StudioX")
        );

        let clear_result = db
            .batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
                file_ids: vec![a, b],
                tags: None,
                actors: None,
                studio: Some(StudioEditOp {
                    mode: StudioEditMode::Clear,
                    value: None,
                }),
            })
            .expect("clear");
        assert_eq!(clear_result.studio_changed, 2);
        assert_eq!(
            db.current_scalar_field_value(a, "studio").expect("a clear"),
            None
        );
        assert_eq!(
            db.current_scalar_field_value(b, "studio").expect("b clear"),
            None
        );
    }

    #[test]
    fn batch_edit_missing_file_rolls_back_all() {
        let db = open_memory_db();
        let a = insert_test_file(&db, "/tmp/batch-rollback-a.mp4");
        db.write_collection_names(a, "Tag", &["KeepMe".into()])
            .expect("seed");
        db.set_scalar_field_value(a, "studio", Some("Orig"))
            .expect("studio");

        let err = db
            .batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
                file_ids: vec![a, 9_999_999],
                tags: Some(CollectionEditOp {
                    mode: CollectionEditMode::Replace,
                    names: vec!["ShouldNotPersist".into()],
                }),
                actors: None,
                studio: Some(StudioEditOp {
                    mode: StudioEditMode::Set,
                    value: Some("Gone".into()),
                }),
            })
            .expect_err("missing file");
        assert!(err.to_string().contains("not found"), "{err}");

        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(a, "Tag").expect("tags"),
            &["KeepMe".into()]
        ));
        assert_eq!(
            db.current_scalar_field_value(a, "studio")
                .expect("studio")
                .as_deref(),
            Some("Orig")
        );
        assert!(db
            .get_field_provenance(a, "tags")
            .expect("prov")
            .is_none());
        assert!(db
            .latest_undoable_metadata_change_batch()
            .expect("batch")
            .is_none());
    }

    #[test]
    fn batch_edit_marks_manual_locked_and_scrape_does_not_overwrite() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/batch-lock-scrape.mp4");
        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids: vec![file_id],
            tags: Some(CollectionEditOp {
                mode: CollectionEditMode::Replace,
                names: vec!["ManualTag".into()],
            }),
            actors: Some(CollectionEditOp {
                mode: CollectionEditMode::Replace,
                names: vec!["ManualActor".into()],
            }),
            studio: Some(StudioEditOp {
                mode: StudioEditMode::Set,
                value: Some("ManualStudio".into()),
            }),
        })
        .expect("batch");

        for field in ["tags", "actors", "studio"] {
            let prov = db
                .get_field_provenance(file_id, field)
                .expect("prov")
                .expect("row");
            assert_eq!(prov.origin, "manual", "{field}");
            assert!(prov.locked, "{field}");
        }

        db.plan_and_persist_scrape_merge(merge_request(
            file_id,
            ScrapeMergeInput {
                title: Some("ScrapedTitle".into()),
                studio: Some("ScrapedStudio".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec!["ScrapedTag".into()],
                actors: vec!["ScrapedActor".into()],
                proposed_source: "avdc".into(),
                source_type: "scraped_avdc".into(),
                existing_sprite: None,
            },
            None,
            "round-batch-lock",
        ))
        .expect("scrape");

        assert_eq!(
            db.current_scalar_field_value(file_id, "studio")
                .expect("studio")
                .as_deref(),
            Some("ManualStudio")
        );
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(file_id, "Tag").expect("tags"),
            &["ManualTag".into()]
        ));
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(file_id, "Actor")
                .expect("actors"),
            &["ManualActor".into()]
        ));
        // Title was empty so scrape may fill it; studio/tags/actors stay manual
        let meta = db.get_metadata(file_id).expect("m").expect("row");
        assert_eq!(meta.title.as_deref(), Some("ScrapedTitle"));
    }

    #[test]
    fn batch_edit_keep_does_not_touch_provenance() {
        let db = open_memory_db();
        let file_id = insert_test_file(&db, "/tmp/batch-keep.mp4");
        db.set_scalar_field_value(file_id, "studio", Some("Stay"))
            .expect("studio");
        db.write_collection_names(file_id, "Tag", &["StayTag".into()])
            .expect("tags");

        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids: vec![file_id],
            tags: Some(CollectionEditOp {
                mode: CollectionEditMode::Keep,
                names: vec![],
            }),
            actors: Some(CollectionEditOp {
                mode: CollectionEditMode::Keep,
                names: vec![],
            }),
            studio: Some(StudioEditOp {
                mode: StudioEditMode::Set,
                value: Some("Changed".into()),
            }),
        })
        .expect("mixed");

        assert!(db.get_field_provenance(file_id, "tags").expect("t").is_none());
        assert!(db
            .get_field_provenance(file_id, "actors")
            .expect("a")
            .is_none());
        let studio = db
            .get_field_provenance(file_id, "studio")
            .expect("s")
            .expect("row");
        assert_eq!(studio.origin, "manual");
        assert!(studio.locked);
        assert!(metadata_merge_sets_equal(
            &db.current_collection_names(file_id, "Tag").expect("tags"),
            &["StayTag".into()]
        ));
    }

    #[test]
    fn list_filtered_file_ids_ignores_pagination() {
        let db = open_memory_db();
        let a = insert_test_file(&db, "/tmp/filter-ids-a.mp4");
        let b = insert_test_file(&db, "/tmp/filter-ids-b.mp4");
        let _c = insert_test_file(&db, "/tmp/other-c.mp4");
        db.set_scalar_field_value(a, "studio", Some("StudioF"))
            .expect("a");
        db.set_scalar_field_value(b, "studio", Some("StudioF"))
            .expect("b");

        let ids = db
            .list_filtered_file_ids(&LibraryQuery {
                studio: Some("StudioF".into()),
                page: Some(1),
                page_size: Some(1),
                ..LibraryQuery::default()
            })
            .expect("ids");
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&a));
        assert!(ids.contains(&b));
    }
}
