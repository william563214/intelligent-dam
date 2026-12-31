use crate::database::{
    codec_bucket_none, Database, FileMediaInfoUpdate,
};
use crate::disk_space::{self, disk_space_error_category};
use crate::ffmpeg::{self, MediaInfo};
use crate::file_status;
use crate::missing_reconcile::DriveCheck;
use crate::path_suppression::PathSuppression;
use crate::phash;
use crate::settings::MediaGenOptions;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use walkdir::WalkDir;

#[allow(non_upper_case_globals)]
const env_phash_batch_size: &str = "IDAM_PHASH_BATCH_SIZE";

#[allow(non_upper_case_globals)]
const default_phash_batch_size: usize = 1;

/// Env `IDAM_PHASH_BATCH_SIZE` (default 1, minimum 1).
pub fn phash_batch_size_from_env() -> usize {
    phash_batch_size_from_value(std::env::var(env_phash_batch_size).ok().as_deref())
}

/// Pure parse for tests (no process env).
pub fn phash_batch_size_from_value(raw: Option<&str>) -> usize {
    match raw {
        Some(v) => match v.trim().parse::<usize>() {
            Ok(n) if n >= 1 => n,
            Ok(_) => {
                eprintln!(
                    "warn: {env_phash_batch_size} must be >= 1; using {default_phash_batch_size}"
                );
                default_phash_batch_size
            }
            Err(_) => {
                eprintln!(
                    "warn: invalid {env_phash_batch_size}={v:?}; using {default_phash_batch_size}"
                );
                default_phash_batch_size
            }
        },
        None => default_phash_batch_size,
    }
}

/// UI / observer payload while scan import computes phashes in batches.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanPhashProgressEvent {
    pub completed: usize,
    pub total: usize,
    pub current_path: Option<String>,
    pub file_id: Option<i64>,
    /// started | batch | finished | failed
    pub phase: String,
}

/// UI / observer payload while scan import probes media info (#130 S1).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanMediaInfoProgressEvent {
    pub completed: usize,
    pub total: usize,
    pub current_path: Option<String>,
    pub file_id: Option<i64>,
    /// started | batch | finished | failed | cancelled
    pub phase: String,
}

#[allow(non_upper_case_globals)]
pub const scan_media_info_progress_event: &str = "scan-media-info-progress";

/// Progress event name for command-driven media-info backfill (#140 N5)
#[allow(non_upper_case_globals)]
pub const backfill_media_info_progress_event: &str = "backfill-media-info-progress";

/// Outcome of a media-info backfill run (#140 N5)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfoBackfillResult {
    /// Rows that gained at least one real media field
    pub filled: usize,
    /// Rows probed in this run (includes failures / none-stream stamps)
    pub processed: usize,
    pub cancelled: bool,
}

/// Terminal progress after batched phash work (success or error).
/// Callers must emit this even when [`process_phash_jobs_in_batches`] fails
/// so the UI does not hang on the last `batch` event.
pub fn scan_phash_terminal_progress(
    completed: usize,
    total: usize,
    failed: bool,
) -> ScanPhashProgressEvent {
    ScanPhashProgressEvent {
        completed,
        total,
        current_path: None,
        file_id: None,
        phase: if failed {
            "failed".into()
        } else {
            "finished".into()
        },
    }
}

#[allow(non_upper_case_globals)]
pub const scan_phash_progress_event: &str = "scan-phash-progress";

#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub path: PathBuf,
    pub size: u64,
    /// Filesystem mtime as unix seconds when known (#130)
    pub mtime: Option<i64>,
}

/// File row that still needs ffmpeg phash (computed outside DB lock).
#[derive(Debug, Clone)]
pub struct PhashJob {
    pub file_id: i64,
    pub path: PathBuf,
}

/// File row that still needs ffprobe media info (computed outside DB lock).
#[derive(Debug, Clone)]
pub struct MediaInfoJob {
    pub file_id: i64,
    pub path: PathBuf,
}

/// Result of registering one path into Files (path-unique).
#[derive(Debug, Clone)]
pub struct ImportedFile {
    pub file_id: i64,
    /// True when this upsert created a new Files row.
    pub is_new: bool,
}

/// Outcome of applying a computed phash (for logs / callers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhashApplyOutcome {
    Written,
    /// Exact phash match (distance 0); provisional row removed and path suppressed.
    SkippedDuplicate {
        keeper_id: i64,
        distance: u32,
        path: PathBuf,
    },
    /// Near match (1..=threshold); row kept as suspected_duplicate — no auto-handle.
    SuspectedDuplicate {
        keeper_id: i64,
        distance: u32,
    },
    /// Confirmed-duplicate phash tombstone hit; provisional row removed.
    Tombstoned {
        keeper_id: Option<i64>,
        path: PathBuf,
    },
    /// No hash produced; only processing→ready cleared when applicable.
    NoHash,
}

/// Internal result of evaluating a phash against existing rows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NearPhashDecision {
    Exact {
        /// Row that was deleted (may differ from the file currently being hashed).
        victim_id: i64,
        keeper_id: i64,
        distance: u32,
        path: PathBuf,
    },
    Suspected {
        victim_id: i64,
        keeper_id: i64,
        distance: u32,
    },
    Tombstoned {
        victim_id: i64,
        keeper_id: Option<i64>,
        path: PathBuf,
    },
}

// 支援的影片副檔名
#[allow(non_upper_case_globals)]
const video_extensions: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg",
];

/// Deleted files and system data at the top of a drive
fn is_system_folder(name: &std::ffi::OsStr) -> bool {
    // Windows and macOS, then the trash of Synology and QNAP, then Synology's own small copies
    [
        "$RECYCLE.BIN",
        "System Volume Information",
        ".Trashes",
        "#recycle",
        "@Recycle",
        "@eaDir",
    ]
    .iter()
    .any(|folder| name.eq_ignore_ascii_case(folder))
        // Linux: one for each user, as in .Trash-1000
        || starts_with_ignore_case(name, b".Trash-")
}

fn starts_with_ignore_case(name: &std::ffi::OsStr, start: &[u8]) -> bool {
    name.as_encoded_bytes()
        .get(..start.len())
        .is_some_and(|found| found.eq_ignore_ascii_case(start))
}

/// True when path has a known video extension (case-insensitive) and was not deleted.
pub fn is_video_path(path: &Path) -> bool {
    // macOS keeps extra data of ABC.mp4 in ._ABC.mp4 on drives of other systems
    if path.file_name().is_some_and(|name| starts_with_ignore_case(name, b"._")) {
        return false;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| video_extensions.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
        && !path.iter().any(is_system_folder)
}

/// Options for directory walk (#96)
#[derive(Debug, Clone, Default)]
pub struct ScanWalkOptions {
    pub exclude_patterns: Vec<String>,
}

/// What a walk found, and what it could not read
#[derive(Debug, Default)]
pub struct ScanWalk {
    pub files: Vec<ScannedFile>,
    pub unreadable: Vec<String>,
    /// More may be found next time, since a drive or the network failed on the way
    pub cut_short: bool,
}

/// Walk directories and collect video files. No DB and no ffmpeg.
/// Exclude patterns are relative to each scan root (#96)
pub fn scan_directories_with_options(paths: &[String], options: &ScanWalkOptions) -> ScanWalk {
    let compiled = crate::settings::compile_scan_exclude_patterns(&options.exclude_patterns);
    let mut found = ScanWalk::default();
    let no_access = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied;
    for root in paths.iter().map(Path::new) {
        let entries = WalkDir::new(root)
            .into_iter()
            .filter_entry(|e| !is_system_folder(e.file_name()));
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    found.cut_short |= e.depth() == 0 || !e.io_error().is_some_and(no_access);
                    found.unreadable.push(e.to_string());
                    continue;
                }
            };
            let path = entry.path();
            if !entry.file_type().is_file()
                || !is_video_path(path)
                || crate::settings::path_matches_compiled_scan_exclude(path, Some(root), &compiled)
            {
                continue;
            }
            let metadata = match std::fs::metadata(path) {
                Ok(metadata) => metadata,
                Err(e) => {
                    found.cut_short |= !no_access(&e);
                    found.unreadable.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok());
            found.files.push(ScannedFile {
                path: path.to_path_buf(),
                size: metadata.len(),
                mtime,
            });
        }
    }
    found
}

/// True when an existing library row is unchanged vs the scanned file (#96)
pub fn scanned_file_unchanged_in_library(existing: &crate::database::FileRecord, scanned: &ScannedFile) -> bool {
    if existing.size != scanned.size {
        return false;
    }
    match (existing.mtime, scanned.mtime) {
        (Some(db_mtime), Some(scan_mtime)) => db_mtime == scan_mtime,
        // Size match is enough when either side lacks mtime
        _ => true,
    }
}

/// True when an unchanged library row still needs scan attention (#96 B3)
///
/// Keep `missing` / `processing` / non-ready / missing-phash rows so upsert can
/// restore `missing`→`ready` and unfinished work is not permanently skipped.
pub fn unchanged_row_needs_scan_attention(existing: &crate::database::FileRecord) -> bool {
    if existing.status != file_status::ready {
        return true;
    }
    existing
        .phash
        .as_ref()
        .map(|h| h.trim().is_empty())
        .unwrap_or(true)
}

/// Drop scanned files that already exist unchanged unless force_rescan (#96)
///
/// Unchanged `ready` rows with a stored phash are skipped. Rows that need
/// status repair (`missing`→`ready`) or still lack phash are kept.
pub fn filter_scanned_for_rescan_mode(
    db: &Database,
    files: &[ScannedFile],
    force_rescan: bool,
) -> Result<Vec<ScannedFile>> {
    if force_rescan {
        return Ok(files.to_vec());
    }
    let mut kept = Vec::with_capacity(files.len());
    for file in files {
        let path_str = match file.path.to_str() {
            Some(s) => s,
            None => continue,
        };
        match db.get_file_by_path(path_str)? {
            Some(existing)
                if scanned_file_unchanged_in_library(&existing, file)
                    && !unchanged_row_needs_scan_attention(&existing) =>
            {
                // Skip already-imported unchanged ready row
            }
            _ => kept.push(file.clone()),
        }
    }
    Ok(kept)
}

/// Compute perceptual hash for a video file (ffmpeg). Safe outside DB lock.
pub fn calculate_phash(file_path: &Path) -> Result<String> {
    phash::calculate_video_phash(file_path)
}

/// Evaluate phash against existing rows.
///
/// THE RULE: automatic exact-delete or near-flag may only target `file_id` (the row
/// just imported/phashed this pass), and only when it is not organized and does not
/// have a running pipeline job. The matched older/existing row is never deleted or
/// flagged automatically. If `file_id` is organized or running → no automatic action.
/// The row that is kept is the one whose phash finished first, not necessarily the
/// lower id.
/// Phash tombstone: only provisional rows without Metadata (still only `file_id`), and not a
/// file the library pointed at before, unless the user confirmed that very file.
/// Rows the user rated, played or locked are never deleted.
/// A match whose file is gone is marked missing and does not count. When only its drive is
/// not connected, the new file is flagged and the match stays as it is.
/// A file the library pointed at before is flagged even when it matches exactly.
/// Already-ignored (victim, keeper) pairs are treated as Distinct.
fn apply_near_phash_policy(
    db: &Database,
    file_id: i64,
    phash_hex: &str,
    suppressions: Option<&PathSuppression>,
    max_distance: u32,
    // Phash tombstones only apply to newly imported provisional rows without Metadata
    allow_phash_tombstone: bool,
) -> Result<Option<NearPhashDecision>> {
    if allow_phash_tombstone {
        if let Some(ts) = db.get_duplicate_tombstone_by_phash(phash_hex)? {
            // Never tombstone-delete the keeper row itself
            if ts.keeper_id == Some(file_id) {
                eprintln!(
                    "phash dedup: skip phash tombstone for keeper file_id {} (tombstone id={})",
                    file_id, ts.id
                );
            } else if !db.has_metadata_row(file_id)?
                && !db.has_personal_marks(file_id)?
                && !returned_unconfirmed(db, file_id)?
            {
                let orphan = db.get_file_by_id(file_id)?;
                let orphan_path = orphan.path;
                eprintln!(
                    "phash dedup: tombstone hit for provisional file_id {} path {} phash {}; \
                     removing (keeper_id={:?})",
                    file_id, orphan_path, phash_hex, ts.keeper_id
                );
                db.remember_watched(&orphan_path, orphan.size, "left")?;
                db.delete_file_record(file_id)?;
                let path_buf = PathBuf::from(&orphan_path);
                if let Some(supp) = suppressions {
                    supp.suppress(&path_buf);
                }
                return Ok(Some(NearPhashDecision::Tombstoned {
                    victim_id: file_id,
                    keeper_id: ts.keeper_id,
                    path: path_buf,
                }));
            }
        }
    }

    loop {
        let Some((other, distance)) =
            db.find_near_phash_duplicate(file_id, phash_hex, max_distance)?
        else {
            return Ok(None);
        };
        if !Path::new(&other.path).exists() {
            let moving_to = db.get_pending_move_to(other.id)?;
            // An interrupted move left this very file here. It is finished once the drive is
            // back, and could not take the place of a row the user has to decide about
            let is_the_same = moving_to.as_ref() == Some(&db.get_file_by_id(file_id)?.path);
            // Nobody can compare the two now, so the user decides
            if !is_the_same && DriveCheck::new(db.looked_through_folders()?).is_offline(&other.path) {
                return apply_near_suspect(db, file_id, other.id, distance);
            }
            // Rows are otherwise marked missing only when a scan ends. A file we are moving
            // ourselves is only gone for a moment
            if moving_to.is_none()
                && db.reconcile_file_missing_status(other.id)?
            {
                continue;
            }
        }
        return match phash::classify_phash_distance(distance, max_distance) {
            phash::PhashMatchKind::Exact if db.was_relinked_from(&db.get_file_by_id(file_id)?)? => {
                apply_near_suspect(db, file_id, other.id, distance)
            }
            phash::PhashMatchKind::Exact => {
                apply_exact_dedup(db, file_id, other.id, distance, suppressions)
            }
            phash::PhashMatchKind::Suspected => {
                apply_near_suspect(db, file_id, other.id, distance)
            }
            phash::PhashMatchKind::Distinct => Ok(None),
        };
    }
}

/// The original that a copy stood in for is back, and the user has not decided about it yet.
/// Not noticed: it is back under another drive name, and the user confirmed a backup that lies
/// in folders of the same names. The two look the same.
fn returned_unconfirmed(db: &Database, file_id: i64) -> Result<bool> {
    let file = db.get_file_by_id(file_id)?;
    Ok(db.was_at_relinked_path(&file)?
        || (db.was_relinked_from(&file)? && !db.was_confirmed_as_duplicate(&file)?))
}

fn apply_exact_dedup(
    db: &Database,
    file_id: i64,
    other_id: i64,
    distance: u32,
    suppressions: Option<&PathSuppression>,
) -> Result<Option<NearPhashDecision>> {
    // THE RULE: only the just-phashed row may be deleted; never the matched other.
    if !db.may_auto_act_on_self(file_id)? {
        eprintln!(
            "phash dedup: exact match file_id {} other {} — just-phashed row organized/running; \
             no automatic action",
            file_id, other_id
        );
        return Ok(None);
    }
    if db.has_personal_marks(file_id)? {
        eprintln!(
            "phash dedup: exact match file_id {} other {} — rated, played or locked by the user; \
             no automatic action",
            file_id, other_id
        );
        return Ok(None);
    }

    let victim_id = file_id;
    let keeper_id = other_id;
    if db.is_ignored_suspected_pair(victim_id, keeper_id)? {
        eprintln!(
            "phash dedup: skip exact delete victim {} keeper {} (already ignored)",
            victim_id, keeper_id
        );
        return Ok(None);
    }
    let orphan = db.get_file_by_id(victim_id)?;
    let orphan_path = orphan.path;
    eprintln!(
        "phash dedup: exact match victim {} path {} (keeper {} distance 0); \
         removing provisional just-phashed row; PathSuppress orphan",
        victim_id, orphan_path, keeper_id
    );
    db.remember_watched(&orphan_path, orphan.size, "left")?;
    db.delete_file_record(victim_id)?;
    let path_buf = PathBuf::from(&orphan_path);
    if let Some(supp) = suppressions {
        supp.suppress(&path_buf);
    } else {
        eprintln!(
            "phash dedup: warning - no PathSuppression bound; orphan {} may re-ingest",
            orphan_path
        );
    }
    Ok(Some(NearPhashDecision::Exact {
        victim_id,
        keeper_id,
        distance,
        path: path_buf,
    }))
}

fn apply_near_suspect(
    db: &Database,
    file_id: i64,
    other_id: i64,
    distance: u32,
) -> Result<Option<NearPhashDecision>> {
    // THE RULE: only flag the just-phashed row; never the matched other.
    if !db.may_auto_act_on_self(file_id)? {
        eprintln!(
            "phash dedup: near match file_id {} other {} — just-phashed row organized/running; \
             no automatic action",
            file_id, other_id
        );
        return Ok(None);
    }

    let victim_id = file_id;
    let keeper_id = other_id;

    if db.is_ignored_suspected_pair(victim_id, keeper_id)? {
        eprintln!(
            "phash dedup: skip re-flag victim {} keeper {} (already ignored)",
            victim_id, keeper_id
        );
        return Ok(None);
    }

    let victim_status = db.get_file_by_id(victim_id)?.status;
    if victim_status == file_status::scrape_failed || victim_status == file_status::missing {
        eprintln!(
            "phash dedup: skip suspected mark for victim {} status={}",
            victim_id, victim_status
        );
        return Ok(None);
    }

    eprintln!(
        "phash dedup: suspected duplicate victim {} (keeper {} distance {}); \
         keeping row as suspected_duplicate — no auto-handle",
        victim_id, keeper_id, distance
    );
    db.mark_suspected_duplicate_atomic(victim_id, keeper_id, distance)?;
    Ok(Some(NearPhashDecision::Suspected {
        victim_id,
        keeper_id,
        distance,
    }))
}

/// Short-lock friendly insert: write rows without waiting on ffmpeg.
/// Returns imported entries and jobs for files that still lack a phash.
///
/// Path policy: upsert by UNIQUE path - same path never double-inserts.
/// Known path with no phash job (`!is_new` and empty jobs for that ingest):
/// Watcher must not enqueue pipeline (path-dedup skip).
/// Paths already in PathSuppression (TTL) are skipped before upsert (orphan quarantine).
///
/// When `compute_phash` is false, no phash jobs are queued and rows are never
/// marked `processing` for hashing (#96 B2).
pub fn import_files_pending_phash(
    db: &Database,
    files: &[ScannedFile],
    suppressions: Option<&PathSuppression>,
    compute_phash: bool,
) -> Result<(Vec<ImportedFile>, Vec<PhashJob>)> {
    let mut imported = Vec::new();
    let mut jobs: Vec<PhashJob> = Vec::new();

    for file in files {
        let path_str = match file.path.to_str() {
            Some(s) => s,
            None => {
                eprintln!("Failed to import file {:?}: non-utf8 path", file.path);
                continue;
            }
        };

        if let Some(supp) = suppressions {
            if supp.is_suppressed(&file.path) {
                eprintln!(
                    "import: skip PathSuppressed path {} (phash orphan TTL / pipeline dest)",
                    path_str
                );
                continue;
            }
        }

        // Path tombstone: same size → skip; different size → clear and continue
        match db.check_path_tombstone(path_str, file.size) {
            Ok(crate::database::PathTombstoneAction::Block) => {
                eprintln!(
                    "import: skip DuplicateTombstone path {} size {} (confirmed duplicate)",
                    path_str, file.size
                );
                if let Some(supp) = suppressions {
                    supp.suppress(&file.path);
                }
                continue;
            }
            Ok(crate::database::PathTombstoneAction::Cleared) => {
                eprintln!(
                    "import: cleared DuplicateTombstone for path {} (size changed to {})",
                    path_str, file.size
                );
            }
            Ok(crate::database::PathTombstoneAction::None) => {}
            Err(e) => {
                eprintln!("import: tombstone path check failed for {}: {}", path_str, e);
            }
        }

        let (file_id, is_new) =
            match db.upsert_file_with_mtime(path_str, file.size, None, file.mtime) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Failed to import file {:?}: {}", file.path, e);
                    continue;
                }
            };

        let record = match db.get_file_by_id(file_id) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Failed to read back imported file {}: {}", path_str, e);
                continue;
            }
        };

        imported.push(ImportedFile {
            file_id: record.id,
            is_new,
        });

        let needs_phash = record
            .phash
            .as_ref()
            .map(|h| h.trim().is_empty())
            .unwrap_or(true);
        if compute_phash && needs_phash && !jobs.iter().any(|j| j.file_id == record.id) {
            // scrape_failed / suspected_duplicate 不可因算 phash 被洗成 processing
            if file_status::allows_transient_processing(&record.status) {
                if let Err(e) = db.update_file_status(record.id, file_status::processing) {
                    eprintln!(
                        "Failed to mark processing for {}: {}",
                        path_str, e
                    );
                }
            }
            jobs.push(PhashJob {
                file_id: record.id,
                path: file.path.clone(),
            });
        } else if !needs_phash && record.status == file_status::processing {
            // Crash after phash write but before clearing processing
            let next = file_status::after_transient_work(file_status::processing);
            if let Err(e) = db.update_file_status(record.id, next) {
                eprintln!(
                    "Failed to recover processing→ready for hashed {}: {}",
                    path_str, e
                );
            }
        } else if !compute_phash
            && needs_phash
            && record.status == file_status::processing
        {
            // Phash disabled: never leave rows stuck in processing (#96 B2)
            let next = file_status::after_transient_work(file_status::processing);
            if let Err(e) = db.update_file_status(record.id, next) {
                eprintln!(
                    "Failed to clear processing with phash disabled for {}: {}",
                    path_str, e
                );
            }
        }
    }

    Ok((imported, jobs))
}

/// Collect media-info jobs for imported rows that still need a probe (#130 B1/S2).
pub fn media_info_jobs_for_imported(
    db: &Database,
    imported: &[ImportedFile],
) -> Vec<MediaInfoJob> {
    let mut jobs = Vec::new();
    for entry in imported {
        let record = match db.get_file_by_id(entry.file_id) {
            Ok(r) => r,
            Err(_) => continue,
        };
        if !Database::record_needs_media_info(&record) {
            continue;
        }
        jobs.push(MediaInfoJob {
            file_id: record.id,
            path: PathBuf::from(&record.path),
        });
    }
    jobs
}

/// One probe attempt outcome (ffprobe runs outside any DB lock).
#[derive(Debug, Clone)]
pub struct MediaProbeResult {
    pub file_id: i64,
    pub path: PathBuf,
    pub info: MediaInfo,
    pub mtime: Option<i64>,
    /// True when probe produced at least one media field
    pub filled: bool,
    pub error: Option<String>,
    /// False when the probe tool (SF2) or the file is unavailable: the file was not judged
    pub should_stamp: bool,
    /// True when classification is spawn / tool-missing (batch ErrorLog once)
    pub tool_unavailable: bool,
}

/// Probe ffprobe for pending jobs with a progress callback (#130 S1).
/// Returns `(results, cancelled)`.
pub fn compute_media_info_jobs_with_progress<F>(
    jobs: &[MediaInfoJob],
    on_progress: F,
) -> (Vec<MediaProbeResult>, bool)
where
    F: FnMut(ScanMediaInfoProgressEvent),
{
    compute_media_info_jobs_with_probe_gate(
        jobs,
        on_progress,
        ffmpeg::check_ffprobe_available(),
        || false,
    )
}

/// Testable entry: `probe_ok` overrides the ffprobe availability check (#130 SF2).
/// `should_cancel` is checked between files (#140 N5).
pub fn compute_media_info_jobs_with_probe_gate<F, C>(
    jobs: &[MediaInfoJob],
    mut on_progress: F,
    probe_ok: bool,
    should_cancel: C,
) -> (Vec<MediaProbeResult>, bool)
where
    F: FnMut(ScanMediaInfoProgressEvent),
    C: Fn() -> bool,
{
    let total = jobs.len();
    let mut results = Vec::with_capacity(total);
    let mut cancelled = false;
    if !probe_ok {
        eprintln!("media info: ffprobe unavailable; skipping probe without stamping");
    }
    on_progress(ScanMediaInfoProgressEvent {
        completed: 0,
        total,
        current_path: jobs
            .first()
            .and_then(|j| j.path.to_str().map(|s| s.to_string())),
        file_id: jobs.first().map(|j| j.file_id),
        phase: "started".into(),
    });
    for (idx, job) in jobs.iter().enumerate() {
        if should_cancel() {
            cancelled = true;
            break;
        }
        let mtime = ffmpeg::file_mtime_unix(&job.path);
        let (info, error, should_stamp, tool_unavailable) = if !probe_ok {
            (
                MediaInfo::default(),
                Some("ffprobe unavailable".to_string()),
                false,
                true,
            )
        } else {
            match ffmpeg::probe_media_info(&job.path) {
                Ok(info) => (info, None, true, false),
                Err(e) => {
                    let unavailable = e.is_tool_unavailable();
                    let msg = e.to_string();
                    // Checked after the probe: the drive may have gone away during it
                    let unreachable = std::fs::metadata(&job.path).is_err();
                    if unavailable || unreachable {
                        eprintln!(
                            "media info: tool or file unavailable for {:?}: {} (no stamp)",
                            job.path, msg
                        );
                    } else {
                        eprintln!(
                            "media info skipped for {:?}: {} (import continues; probe stamped)",
                            job.path, msg
                        );
                    }
                    (MediaInfo::default(), Some(msg), !unavailable && !unreachable, unavailable)
                }
            }
        };
        let filled = info.has_any();
        results.push(MediaProbeResult {
            file_id: job.file_id,
            path: job.path.clone(),
            info,
            mtime,
            filled,
            error,
            should_stamp,
            tool_unavailable,
        });
        on_progress(ScanMediaInfoProgressEvent {
            completed: idx + 1,
            total,
            current_path: job.path.to_str().map(|s| s.to_string()),
            file_id: Some(job.file_id),
            phase: "batch".into(),
        });
    }
    let completed = results.len();
    on_progress(ScanMediaInfoProgressEvent {
        completed,
        total,
        current_path: None,
        file_id: None,
        phase: if cancelled {
            "cancelled".into()
        } else {
            "finished".into()
        },
    });
    (results, cancelled)
}

/// Map probe result codecs for DB write (#140 N4).
/// Successful probes write [`codec_bucket_none`] for absent streams so stats
/// can tell failure apart from confirmed no-stream without a schema bump.
fn media_codec_for_write(probe_ok: bool, codec: &Option<String>) -> Option<String> {
    if probe_ok {
        Some(
            codec
                .clone()
                .unwrap_or_else(|| codec_bucket_none.to_string()),
        )
    } else {
        codec.clone()
    }
}

/// One ErrorLog for all files that were not there, which says nothing about the files
fn log_unreachable_media(db: &Database, files: usize) {
    if files == 0 {
        return;
    }
    if let Err(log_err) = db.insert_error_log(
        "ffprobe",
        None,
        None,
        "files not reachable; media probe left for later",
        Some(&format!("files={files}")),
    ) {
        eprintln!("warn: ErrorLog after unreachable media files: {log_err}");
    }
}

/// Persist probe stamps + media fields in short batched transactions (#130 S3).
/// Returns count of rows that gained at least one media field (not mtime-only stamps).
pub fn write_media_info(db: &Database, results: &[MediaProbeResult]) -> Result<usize> {
    if results.is_empty() {
        return Ok(0);
    }

    // SF2: tool missing → one ErrorLog for the batch, no permanent stamps
    let tool_unavailable = results.iter().any(|r| r.tool_unavailable);
    if tool_unavailable {
        let n = results.iter().filter(|r| r.tool_unavailable).count();
        if let Err(log_err) = db.insert_error_log(
            "ffprobe",
            None,
            None,
            "ffprobe unavailable; media probe skipped for batch",
            Some(&format!("files={n}")),
        ) {
            eprintln!("warn: ErrorLog after ffprobe unavailable: {log_err}");
        }
    }

    log_unreachable_media(
        db,
        results.iter().filter(|r| !r.should_stamp && !r.tool_unavailable).count(),
    );

    let updates: Vec<(i64, FileMediaInfoUpdate, bool)> = results
        .iter()
        .filter(|r| r.should_stamp)
        .filter_map(|r| {
            // Prefer FS mtime; fall back to existing DB mtime so stamp matches column
            // Never invent 0 — without a real mtime leave unstamped (rare FS edge)
            let probed_mtime = r.mtime.or_else(|| {
                db.get_file_by_id(r.file_id)
                    .ok()
                    .and_then(|row| row.mtime)
            })?;
            let probe_ok = r.error.is_none();
            let update = FileMediaInfoUpdate {
                duration: r.info.duration,
                width: r.info.width,
                height: r.info.height,
                video_codec: media_codec_for_write(probe_ok, &r.info.video_codec),
                audio_codec: media_codec_for_write(probe_ok, &r.info.audio_codec),
                bitrate: r.info.bitrate,
                framerate: r.info.framerate,
                mtime: r.mtime.or(Some(probed_mtime)),
                media_probed_mtime: Some(probed_mtime),
            };
            Some((r.file_id, update, r.filled))
        })
        .collect();

    // N6 / SF2: per-file ErrorLog only for stamped failures (bad file / timeout)
    for r in results {
        if !r.should_stamp {
            continue;
        }
        if let Some(ref err) = r.error {
            if let Err(log_err) = db.insert_error_log(
                "ffprobe",
                Some(r.file_id),
                r.path.to_str(),
                &format!("media probe failed: {err}"),
                None,
            ) {
                eprintln!("warn: ErrorLog after ffprobe failure: {log_err}");
            }
        }
    }

    if updates.is_empty() {
        return Ok(0);
    }
    Ok(db.write_file_media_info_batch(&updates)?)
}

/// Probe + write media info for imported rows. Never fails the scan on ffprobe errors.
pub fn fill_media_info_for_imported(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    imported: &[ImportedFile],
) -> Result<usize> {
    fill_media_info_for_imported_with_progress(db, imported, |_| {})
}

/// Same as [`fill_media_info_for_imported`] with progress callbacks (#130 S1).
pub fn fill_media_info_for_imported_with_progress<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    imported: &[ImportedFile],
    on_progress: F,
) -> Result<usize>
where
    F: FnMut(ScanMediaInfoProgressEvent),
{
    let jobs = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
        media_info_jobs_for_imported(&guard, imported)
    };
    if jobs.is_empty() {
        return Ok(0);
    }
    let (results, _cancelled) = compute_media_info_jobs_with_progress(&jobs, on_progress);
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
    write_media_info(&guard, &results)
}

/// Backfill with progress callbacks and cooperative cancel (#130 / #140 N5).
/// `cancel` is checked between files; callers own the flag (command layer or test-local).
pub fn backfill_media_info_with_progress<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    limit: usize,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<MediaInfoBackfillResult>
where
    F: FnMut(ScanMediaInfoProgressEvent),
{
    // Looking for files that can be read may take a while
    let progress = |phase: &str| ScanMediaInfoProgressEvent {
        completed: 0,
        total: 0,
        current_path: None,
        file_id: None,
        phase: phase.into(),
    };
    on_progress(progress("started"));
    let (candidates, mut drives) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
        let mut files = guard.list_files_needing_media_info(i64::MAX as usize)?;
        // Once more, but after the others: most of them are damaged
        files.extend(guard.list_files_without_any_media_info()?);
        (files, DriveCheck::new(guard.looked_through_folders()?))
    };
    // Files of an unplugged drive must not use up the limit every time
    let mut jobs: Vec<MediaInfoJob> = Vec::new();
    let mut unreachable = 0;
    for (file_id, path) in candidates {
        if jobs.len() >= limit || cancel.load(Ordering::SeqCst) {
            break;
        }
        // Changed since the failed probe: in both lists
        if jobs.iter().any(|job| job.file_id == file_id) {
            continue;
        }
        // Each look at a dead network drive can take long
        if drives.is_offline(&path) {
            unreachable += 1;
        } else if Path::new(&path).exists() {
            jobs.push(MediaInfoJob { file_id, path: path.into() });
        } else {
            unreachable += 1;
            drives.look_again(&path);
        }
    }
    if unreachable > 0 {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
        log_unreachable_media(&guard, unreachable);
    }
    if jobs.is_empty() {
        let cancelled = cancel.load(Ordering::SeqCst);
        on_progress(progress(if cancelled { "cancelled" } else { "finished" }));
        return Ok(MediaInfoBackfillResult {
            filled: 0,
            processed: 0,
            cancelled,
        });
    }
    let (results, cancelled) = compute_media_info_jobs_with_probe_gate(
        &jobs,
        on_progress,
        ffmpeg::check_ffprobe_available(),
        || cancel.load(Ordering::SeqCst),
    );
    let processed = results.len();
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
    let filled = write_media_info(&guard, &results)?;
    Ok(MediaInfoBackfillResult {
        filled,
        processed,
        cancelled,
    })
}

/// Clear `processing` on rows that already have a phash (interrupted write_phashes).
/// Rows still lacking phash stay `processing` so a later import can re-queue them.
pub fn recover_interrupted_phash_processing(db: &Database) -> Result<usize> {
    Ok(db.recover_processing_rows_with_phash()?)
}

/// Persist a startup / scan recovery failure the same way pending-move does.
pub fn log_interrupted_phash_recovery_failure(db: &Database, err: &anyhow::Error) {
    if let Err(log_err) = db.insert_error_log(
        "phash",
        None,
        None,
        &format!("interrupted phash processing recovery failed: {err:#}"),
        None,
    ) {
        eprintln!("warn: ErrorLog after phash processing recovery failure: {log_err}");
    }
}

/// Progress hook for [`process_phash_jobs_in_batches`].
#[derive(Debug, Clone)]
pub struct PhashBatchProgress<'a> {
    pub completed: usize,
    pub total: usize,
    pub current_path: Option<&'a Path>,
    pub file_id: Option<i64>,
    /// before_batch | after_batch
    pub phase: &'static str,
}

/// Compute phashes in batches and call `write_phashes` after each batch so
/// near-dup comparisons see hashes already committed by earlier batches.
///
/// ffmpeg work runs **without** holding `db`; only `write_phashes` locks briefly.
pub fn process_phash_jobs_in_batches<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    jobs: &[PhashJob],
    suppressions: Option<&PathSuppression>,
    max_distance: u32,
    batch_size: usize,
    mut on_progress: F,
) -> Result<Vec<(i64, PhashApplyOutcome)>>
where
    F: FnMut(PhashBatchProgress<'_>),
{
    let batch_size = batch_size.max(1);
    let total = jobs.len();
    let mut all_outcomes = Vec::with_capacity(total);
    let mut completed = 0usize;

    for chunk in jobs.chunks(batch_size) {
        let current_path = chunk.first().map(|j| j.path.as_path());
        let file_id = chunk.first().map(|j| j.file_id);
        on_progress(PhashBatchProgress {
            completed,
            total,
            current_path,
            file_id,
            phase: "before_batch",
        });

        let results = compute_phash_jobs(chunk.to_vec());
        let outcomes = {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))?;
            write_phashes(&guard, &results, suppressions, max_distance)?
        };
        completed = completed.saturating_add(chunk.len());
        on_progress(PhashBatchProgress {
            completed,
            total,
            current_path,
            file_id,
            phase: "after_batch",
        });
        all_outcomes.extend(outcomes);
    }

    Ok(all_outcomes)
}

/// Run ffmpeg phash for pending jobs. No DB access.
///
/// Under `test-support`, a sidecar `<path>.phash` (hex string) short-circuits ffmpeg
/// so watcher e2e can lock exact/near policy without real video encodes.
pub fn compute_phash_jobs(jobs: Vec<PhashJob>) -> Vec<(i64, Option<String>)> {
    let mut results = Vec::with_capacity(jobs.len());
    for job in jobs {
        #[cfg(feature = "test-support")]
        if let Some(h) = read_test_phash_sidecar(&job.path) {
            results.push((job.file_id, Some(h)));
            continue;
        }
        let hash = match calculate_phash(&job.path) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!(
                    "phash skipped for {:?}: {:#} (import continues without phash)",
                    job.path, e
                );
                None
            }
        };
        results.push((job.file_id, hash));
    }
    results
}

#[cfg(feature = "test-support")]
fn read_test_phash_sidecar(path: &Path) -> Option<String> {
    let sidecar = {
        let mut s = path.as_os_str().to_os_string();
        s.push(".phash");
        PathBuf::from(s)
    };
    let raw = std::fs::read_to_string(&sidecar).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// True when Metadata.cover_image already has a non-empty value
pub fn cover_image_already_present(existing: Option<&str>) -> bool {
    existing.map(|s| !s.trim().is_empty()).unwrap_or(false)
}

/// Decision for scan-time cover extraction (pure helper for tests)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverEnsureDecision {
    SkipExisting,
    AttemptExtract,
}

pub fn decide_cover_ensure(existing: Option<&str>) -> CoverEnsureDecision {
    if cover_image_already_present(existing) {
        CoverEnsureDecision::SkipExisting
    } else {
        CoverEnsureDecision::AttemptExtract
    }
}

/// Outcome of best-effort scan cover extraction
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanCoverOutcome {
    SkippedExisting,
    Written(String),
    Failed(String),
}

/// UI / observer payload while background scan cover extraction runs
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanCoverProgressEvent {
    pub completed: usize,
    pub total: usize,
    pub file_id: Option<i64>,
    /// started | progress | finished | failed
    pub phase: String,
}

#[allow(non_upper_case_globals)]
pub const scan_cover_progress_event: &str = "scan-cover-progress";

/// Snapshot used so ffmpeg work can run without holding the DB lock
#[derive(Debug, Clone)]
pub struct CoverExtractJob {
    pub file_id: i64,
    pub video_path: PathBuf,
}

/// Cover files live under `{app_data}/covers/` (asset protocol `$APPDATA/**`)
pub fn cover_output_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("covers")
}

fn remove_path_quiet(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn cover_file_non_empty(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

/// Unique staging path so concurrent cover jobs never share a filename.
/// Skip / failure only deletes this path — never a path already stored in DB.
pub fn unique_cover_staging_path(cover_dir: &Path, file_id: i64) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    cover_dir.join(format!("cover_{file_id}_{nanos}.jpg"))
}

/// Commit a staging cover file into Metadata, or delete only that staging file on skip/fail.
pub fn finalize_cover_staging_file(
    db: &Database,
    file_id: i64,
    staging_path: &Path,
) -> ScanCoverOutcome {
    if !cover_file_non_empty(staging_path) {
        remove_path_quiet(staging_path);
        return ScanCoverOutcome::Failed("scan cover extract produced empty file".into());
    }
    let cover_str = match staging_path.to_str() {
        Some(s) => s.to_string(),
        None => {
            remove_path_quiet(staging_path);
            return ScanCoverOutcome::Failed("cover path is not utf-8".into());
        }
    };
    match write_scan_cover_if_empty(db, file_id, &cover_str) {
        Ok(ScanCoverOutcome::Written(p)) => ScanCoverOutcome::Written(p),
        Ok(ScanCoverOutcome::SkippedExisting) => {
            // Only delete this task's staging file; never touch DB-pointed path
            remove_path_quiet(staging_path);
            ScanCoverOutcome::SkippedExisting
        }
        Ok(other) => other,
        Err(e) => {
            remove_path_quiet(staging_path);
            ScanCoverOutcome::Failed(format!("cover metadata write: {e:#}"))
        }
    }
}

/// Collect cover jobs for ids that still need a cover (short DB read)
pub fn collect_cover_extract_jobs(
    db: &Database,
    file_ids: &[i64],
) -> Result<Vec<CoverExtractJob>> {
    let mut jobs = Vec::new();
    for &file_id in file_ids {
        let file = match db.get_file_by_id(file_id) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let existing_cover = match db.get_metadata(file_id)? {
            Some(meta) => meta.cover_image,
            None => None,
        };
        if decide_cover_ensure(existing_cover.as_deref()) == CoverEnsureDecision::SkipExisting {
            continue;
        }
        jobs.push(CoverExtractJob {
            file_id,
            video_path: PathBuf::from(file.path),
        });
    }
    Ok(jobs)
}

/// Persist a cover path if still empty via conditional SQL only (no full-row UPSERT)
pub fn write_scan_cover_if_empty(
    db: &Database,
    file_id: i64,
    cover_path: &str,
) -> Result<ScanCoverOutcome> {
    match db.set_cover_image_if_empty(file_id, cover_path)? {
        true => Ok(ScanCoverOutcome::Written(cover_path.to_string())),
        false => Ok(ScanCoverOutcome::SkippedExisting),
    }
}

/// Best-effort: extract one frame into cover_image when missing.
#[cfg(test)]
fn try_ensure_scan_cover(
    db: &Database,
    file_id: i64,
    cover_dir: &Path,
) -> ScanCoverOutcome {
    try_ensure_scan_cover_with(db, file_id, cover_dir, |video, output| {
        crate::ffmpeg::generate_thumbnail_blocking(video, output, None)
    })
}

/// Injectable extract hook so unit tests can force failure without ffmpeg
#[cfg(test)]
fn try_ensure_scan_cover_with<F>(
    db: &Database,
    file_id: i64,
    cover_dir: &Path,
    extract: F,
) -> ScanCoverOutcome
where
    F: FnOnce(&Path, &Path) -> anyhow::Result<()>,
{
    let file = match db.get_file_by_id(file_id) {
        Ok(f) => f,
        Err(e) => return ScanCoverOutcome::Failed(format!("file lookup: {e}")),
    };

    let existing_cover = match db.get_metadata(file_id) {
        Ok(Some(meta)) => meta.cover_image.clone(),
        Ok(None) => None,
        Err(e) => return ScanCoverOutcome::Failed(format!("metadata lookup: {e}")),
    };

    if decide_cover_ensure(existing_cover.as_deref()) == CoverEnsureDecision::SkipExisting {
        return ScanCoverOutcome::SkippedExisting;
    }

    if let Err(e) = std::fs::create_dir_all(cover_dir) {
        let msg = format!("cover output dir: {e}");
        let _ = db.insert_error_log("ffmpeg", Some(file_id), Some(&file.path), &msg, None);
        return ScanCoverOutcome::Failed(msg);
    }

    let staging_path = unique_cover_staging_path(cover_dir, file_id);
    let video_path = PathBuf::from(&file.path);
    if let Err(e) = extract(&video_path, &staging_path) {
        remove_path_quiet(&staging_path);
        let msg = format!("scan cover extract failed: {e:#}");
        let _ = db.insert_error_log("ffmpeg", Some(file_id), Some(&file.path), &msg, None);
        return ScanCoverOutcome::Failed(msg);
    }

    let outcome = finalize_cover_staging_file(db, file_id, &staging_path);
    if let ScanCoverOutcome::Failed(ref msg) = outcome {
        let _ = db.insert_error_log("ffmpeg", Some(file_id), Some(&file.path), msg, None);
    }
    outcome
}

/// Run cover extraction for many ids without holding the DB during ffmpeg.
/// `cover_dir` should be under app data (`covers/`). Never fails the scan.
pub fn ensure_scan_covers(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    cover_dir: &Path,
    options: MediaGenOptions,
) -> Vec<(i64, ScanCoverOutcome)> {
    ensure_scan_covers_with_probe(
        db,
        file_ids,
        cover_dir,
        options,
        disk_space::available_disk_bytes,
    )
}

/// Injectable free-space probe for tests (#75)
pub fn ensure_scan_covers_with_probe<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    cover_dir: &Path,
    options: MediaGenOptions,
    probe: F,
) -> Vec<(i64, ScanCoverOutcome)>
where
    F: Fn(&Path) -> std::io::Result<u64>,
{
    if file_ids.is_empty() {
        return Vec::new();
    }

    let jobs = {
        let guard = match db.lock() {
            Ok(g) => g,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanCoverOutcome::Failed(format!("Database lock error: {e}")),
                        )
                    })
                    .collect();
            }
        };
        match collect_cover_extract_jobs(&guard, file_ids) {
            Ok(j) => j,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanCoverOutcome::Failed(format!("collect cover jobs: {e:#}")),
                        )
                    })
                    .collect();
            }
        }
    };

    let mut outcomes = Vec::with_capacity(file_ids.len());
    let mut attempted = std::collections::HashSet::new();

    if let Err(e) = std::fs::create_dir_all(cover_dir) {
        let msg = format!("cover output dir: {e}");
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log("ffmpeg", None, None, &msg, None);
        }
        return file_ids
            .iter()
            .map(|id| (*id, ScanCoverOutcome::Failed(msg.clone())))
            .collect();
    }

    // Disk gate runs before ffmpeg so space-skip tests need no ffmpeg binary (#75)
    if let Err(msg) =
        disk_space::ensure_min_free_disk_with(cover_dir, options.min_free_disk_mb, &probe)
    {
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log_with_level(
                disk_space_error_category,
                None,
                Some(&cover_dir.to_string_lossy()),
                &msg,
                None,
                "warn",
            );
        }
        for job in &jobs {
            attempted.insert(job.file_id);
            outcomes.push((job.file_id, ScanCoverOutcome::Failed(msg.clone())));
        }
        for &file_id in file_ids {
            if !attempted.contains(&file_id) && !outcomes.iter().any(|(id, _)| *id == file_id) {
                outcomes.push((file_id, ScanCoverOutcome::SkippedExisting));
            }
        }
        return outcomes;
    }

    if !crate::ffmpeg::check_ffmpeg_available() {
        let msg = "ffmpeg not available; scan cover batch skipped".to_string();
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log("ffmpeg", None, None, &msg, None);
        }
        return file_ids
            .iter()
            .map(|id| (*id, ScanCoverOutcome::Failed(msg.clone())))
            .collect();
    }

    for job in jobs {
        attempted.insert(job.file_id);
        let staging_path = unique_cover_staging_path(cover_dir, job.file_id);
        match crate::ffmpeg::generate_thumbnail_blocking(&job.video_path, &staging_path, None) {
            Ok(()) => {
                let write_outcome = match db.lock() {
                    Ok(guard) => {
                        let outcome =
                            finalize_cover_staging_file(&guard, job.file_id, &staging_path);
                        if let ScanCoverOutcome::Failed(ref msg) = outcome {
                            let _ = guard.insert_error_log(
                                "ffmpeg",
                                Some(job.file_id),
                                job.video_path.to_str(),
                                msg,
                                None,
                            );
                        }
                        outcome
                    }
                    Err(e) => {
                        remove_path_quiet(&staging_path);
                        ScanCoverOutcome::Failed(format!("Database lock error: {e}"))
                    }
                };
                outcomes.push((job.file_id, write_outcome));
            }
            Err(e) => {
                remove_path_quiet(&staging_path);
                let msg = format!("scan cover extract failed: {e:#}");
                if let Ok(guard) = db.lock() {
                    let _ = guard.insert_error_log(
                        "ffmpeg",
                        Some(job.file_id),
                        job.video_path.to_str(),
                        &msg,
                        None,
                    );
                }
                outcomes.push((job.file_id, ScanCoverOutcome::Failed(msg)));
            }
        }
    }

    for &file_id in file_ids {
        if !attempted.contains(&file_id) && !outcomes.iter().any(|(id, _)| *id == file_id) {
            outcomes.push((file_id, ScanCoverOutcome::SkippedExisting));
        }
    }

    outcomes
}

/// Outcome of best-effort scan sprite generation (#96)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanSpriteOutcome {
    SkippedExisting,
    Written(String),
    Failed(String),
}

/// UI payload while background scan sprite generation runs
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSpriteProgressEvent {
    pub completed: usize,
    pub total: usize,
    pub file_id: Option<i64>,
    /// started | progress | finished | failed
    pub phase: String,
}

#[allow(non_upper_case_globals)]
pub const scan_sprite_progress_event: &str = "scan-sprite-progress";

/// Sprite files live under `{app_data}/sprites/`
pub fn sprite_output_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("sprites")
}

/// True when Metadata.sprite_sheet_path already has a non-empty value
pub fn sprite_already_present(existing: Option<&str>) -> bool {
    existing.map(|s| !s.trim().is_empty()).unwrap_or(false)
}

pub(crate) fn unique_sprite_staging_path(sprite_dir: &Path, file_id: i64) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    sprite_dir.join(format!("sprite_{file_id}_{nanos}.jpg"))
}

/// Collect sprite jobs for ids that still need a sprite (or all when force)
pub fn collect_sprite_jobs(
    db: &Database,
    file_ids: &[i64],
    force: bool,
) -> Result<Vec<CoverExtractJob>> {
    let mut jobs = Vec::new();
    for &file_id in file_ids {
        let file = match db.get_file_by_id(file_id) {
            Ok(f) => f,
            Err(_) => continue,
        };
        if !force {
            let existing = match db.get_metadata(file_id)? {
                Some(meta) => meta.sprite_sheet_path,
                None => None,
            };
            if sprite_already_present(existing.as_deref()) {
                continue;
            }
        }
        jobs.push(CoverExtractJob {
            file_id,
            video_path: PathBuf::from(file.path),
        });
    }
    Ok(jobs)
}

/// Run sprite generation for many ids without holding the DB during ffmpeg.
pub fn ensure_scan_sprites(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    sprite_dir: &Path,
    force: bool,
    options: MediaGenOptions,
) -> Vec<(i64, ScanSpriteOutcome)> {
    ensure_scan_sprites_with_probe(
        db,
        file_ids,
        sprite_dir,
        force,
        options,
        disk_space::available_disk_bytes,
    )
}

/// Injectable free-space probe for tests (#75)
pub fn ensure_scan_sprites_with_probe<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    sprite_dir: &Path,
    force: bool,
    options: MediaGenOptions,
    probe: F,
) -> Vec<(i64, ScanSpriteOutcome)>
where
    F: Fn(&Path) -> std::io::Result<u64>,
{
    if file_ids.is_empty() {
        return Vec::new();
    }

    let jobs = {
        let guard = match db.lock() {
            Ok(g) => g,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanSpriteOutcome::Failed(format!("Database lock error: {e}")),
                        )
                    })
                    .collect();
            }
        };
        match collect_sprite_jobs(&guard, file_ids, force) {
            Ok(j) => j,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanSpriteOutcome::Failed(format!("collect sprite jobs: {e:#}")),
                        )
                    })
                    .collect();
            }
        }
    };

    let mut outcomes = Vec::with_capacity(file_ids.len());
    let mut attempted = std::collections::HashSet::new();

    if let Err(e) = std::fs::create_dir_all(sprite_dir) {
        let msg = format!("sprite output dir: {e}");
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log("ffmpeg", None, None, &msg, None);
        }
        return file_ids
            .iter()
            .map(|id| (*id, ScanSpriteOutcome::Failed(msg.clone())))
            .collect();
    }

    // Disk gate runs before ffmpeg so space-skip tests need no ffmpeg binary (#75)
    if let Err(msg) =
        disk_space::ensure_min_free_disk_with(sprite_dir, options.min_free_disk_mb, &probe)
    {
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log_with_level(
                disk_space_error_category,
                None,
                Some(&sprite_dir.to_string_lossy()),
                &msg,
                None,
                "warn",
            );
        }
        for job in &jobs {
            attempted.insert(job.file_id);
            outcomes.push((job.file_id, ScanSpriteOutcome::Failed(msg.clone())));
        }
        for &file_id in file_ids {
            if !attempted.contains(&file_id) && !outcomes.iter().any(|(id, _)| *id == file_id) {
                outcomes.push((file_id, ScanSpriteOutcome::SkippedExisting));
            }
        }
        return outcomes;
    }

    if !crate::ffmpeg::check_ffmpeg_available() {
        let msg = "ffmpeg not available; scan sprite batch skipped".to_string();
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log("ffmpeg", None, None, &msg, None);
        }
        return file_ids
            .iter()
            .map(|id| (*id, ScanSpriteOutcome::Failed(msg.clone())))
            .collect();
    }

    let grid = crate::ffmpeg::sprite_grid_from_density(options.thumbnail_density);
    for job in jobs {
        attempted.insert(job.file_id);
        let staging_path = unique_sprite_staging_path(sprite_dir, job.file_id);
        match crate::ffmpeg::generate_sprite_sheet_blocking(
            &job.video_path,
            &staging_path,
            grid,
        ) {
            Ok(vtt_path) => {
                let write_outcome = match db.lock() {
                    Ok(guard) => {
                        let result = if force {
                            guard
                                .set_sprite_sheet_path(job.file_id, &vtt_path)
                                .map(|_| ScanSpriteOutcome::Written(vtt_path.clone()))
                        } else {
                            guard
                                .set_sprite_sheet_path_if_empty(job.file_id, &vtt_path)
                                .map(|wrote| {
                                    if wrote {
                                        ScanSpriteOutcome::Written(vtt_path.clone())
                                    } else {
                                        remove_path_quiet(Path::new(&vtt_path));
                                        remove_path_quiet(&staging_path);
                                        ScanSpriteOutcome::SkippedExisting
                                    }
                                })
                        };
                        match result {
                            Ok(outcome) => outcome,
                            Err(e) => {
                                remove_path_quiet(Path::new(&vtt_path));
                                remove_path_quiet(&staging_path);
                                let msg = format!("sprite metadata write: {e}");
                                let _ = guard.insert_error_log(
                                    "ffmpeg",
                                    Some(job.file_id),
                                    job.video_path.to_str(),
                                    &msg,
                                    None,
                                );
                                ScanSpriteOutcome::Failed(msg)
                            }
                        }
                    }
                    Err(e) => {
                        remove_path_quiet(Path::new(&vtt_path));
                        remove_path_quiet(&staging_path);
                        ScanSpriteOutcome::Failed(format!("Database lock error: {e}"))
                    }
                };
                outcomes.push((job.file_id, write_outcome));
            }
            Err(e) => {
                remove_path_quiet(&staging_path);
                remove_path_quiet(&staging_path.with_extension("vtt"));
                let msg = format!("scan sprite generate failed: {e:#}");
                if let Ok(guard) = db.lock() {
                    let _ = guard.insert_error_log(
                        "ffmpeg",
                        Some(job.file_id),
                        job.video_path.to_str(),
                        &msg,
                        None,
                    );
                }
                outcomes.push((job.file_id, ScanSpriteOutcome::Failed(msg)));
            }
        }
    }

    for &file_id in file_ids {
        if !attempted.contains(&file_id) && !outcomes.iter().any(|(id, _)| *id == file_id) {
            outcomes.push((file_id, ScanSpriteOutcome::SkippedExisting));
        }
    }

    outcomes
}

/// Collect cover jobs optionally forcing re-extract (#96 regenerate)
pub fn collect_cover_extract_jobs_with_force(
    db: &Database,
    file_ids: &[i64],
    force: bool,
) -> Result<Vec<CoverExtractJob>> {
    if !force {
        return collect_cover_extract_jobs(db, file_ids);
    }
    let mut jobs = Vec::new();
    for &file_id in file_ids {
        let file = match db.get_file_by_id(file_id) {
            Ok(f) => f,
            Err(_) => continue,
        };
        jobs.push(CoverExtractJob {
            file_id,
            video_path: PathBuf::from(file.path),
        });
    }
    Ok(jobs)
}

/// Cover ensure with optional force overwrite (#96 regenerate)
pub fn ensure_scan_covers_with_force(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    cover_dir: &Path,
    force: bool,
    options: MediaGenOptions,
) -> Vec<(i64, ScanCoverOutcome)> {
    if !force {
        return ensure_scan_covers(db, file_ids, cover_dir, options);
    }
    ensure_scan_covers_with_force_probe(
        db,
        file_ids,
        cover_dir,
        options,
        disk_space::available_disk_bytes,
    )
}

fn ensure_scan_covers_with_force_probe<F>(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    file_ids: &[i64],
    cover_dir: &Path,
    options: MediaGenOptions,
    probe: F,
) -> Vec<(i64, ScanCoverOutcome)>
where
    F: Fn(&Path) -> std::io::Result<u64>,
{
    if file_ids.is_empty() {
        return Vec::new();
    }
    let jobs = {
        let guard = match db.lock() {
            Ok(g) => g,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanCoverOutcome::Failed(format!("Database lock error: {e}")),
                        )
                    })
                    .collect();
            }
        };
        match collect_cover_extract_jobs_with_force(&guard, file_ids, true) {
            Ok(j) => j,
            Err(e) => {
                return file_ids
                    .iter()
                    .map(|id| {
                        (
                            *id,
                            ScanCoverOutcome::Failed(format!("collect cover jobs: {e:#}")),
                        )
                    })
                    .collect();
            }
        }
    };
    let _ = std::fs::create_dir_all(cover_dir);
    if let Err(msg) =
        disk_space::ensure_min_free_disk_with(cover_dir, options.min_free_disk_mb, &probe)
    {
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log_with_level(
                disk_space_error_category,
                None,
                Some(&cover_dir.to_string_lossy()),
                &msg,
                None,
                "warn",
            );
        }
        return jobs
            .into_iter()
            .map(|job| (job.file_id, ScanCoverOutcome::Failed(msg.clone())))
            .collect();
    }
    if !crate::ffmpeg::check_ffmpeg_available() {
        let msg = "ffmpeg not available; cover regenerate skipped".to_string();
        return file_ids
            .iter()
            .map(|id| (*id, ScanCoverOutcome::Failed(msg.clone())))
            .collect();
    }
    let mut outcomes = Vec::new();
    for job in jobs {
        let staging_path = unique_cover_staging_path(cover_dir, job.file_id);
        match crate::ffmpeg::generate_thumbnail_blocking(&job.video_path, &staging_path, None) {
            Ok(()) => {
                if !cover_file_non_empty(&staging_path) {
                    remove_path_quiet(&staging_path);
                    outcomes.push((
                        job.file_id,
                        ScanCoverOutcome::Failed("cover extract produced empty file".into()),
                    ));
                    continue;
                }
                let cover_str = match staging_path.to_str() {
                    Some(s) => s.to_string(),
                    None => {
                        remove_path_quiet(&staging_path);
                        outcomes.push((
                            job.file_id,
                            ScanCoverOutcome::Failed("cover path is not utf-8".into()),
                        ));
                        continue;
                    }
                };
                let write_outcome = match db.lock() {
                    Ok(guard) => match guard.set_cover_image(job.file_id, &cover_str) {
                        Ok(()) => ScanCoverOutcome::Written(cover_str),
                        Err(e) => {
                            remove_path_quiet(&staging_path);
                            ScanCoverOutcome::Failed(format!("cover metadata write: {e}"))
                        }
                    },
                    Err(e) => {
                        remove_path_quiet(&staging_path);
                        ScanCoverOutcome::Failed(format!("Database lock error: {e}"))
                    }
                };
                outcomes.push((job.file_id, write_outcome));
            }
            Err(e) => {
                remove_path_quiet(&staging_path);
                outcomes.push((
                    job.file_id,
                    ScanCoverOutcome::Failed(format!("cover extract failed: {e:#}")),
                ));
            }
        }
    }
    outcomes
}

/// Short-lock friendly write-back of computed phashes.
/// Exact → remove provisional + PathSuppress; near → suspected_duplicate (keep).
/// Only clears processing→ready on surviving non-suspected rows.
///
/// Rescan: if the row already had a non-empty phash, write/update only — no
/// automatic delete/flag (simplest correct option under THE RULE).
pub fn write_phashes(
    db: &Database,
    results: &[(i64, Option<String>)],
    suppressions: Option<&PathSuppression>,
    max_distance: u32,
) -> Result<Vec<(i64, PhashApplyOutcome)>> {
    let mut outcomes = Vec::with_capacity(results.len());
    for (file_id, phash_opt) in results {
        // Row may already be gone (e.g. concurrent dedup)
        let existing = match db.get_file_by_id(*file_id) {
            Ok(r) => r,
            Err(_) => continue,
        };

        if let Some(hash) = phash_opt {
            let already_hashed = existing
                .phash
                .as_ref()
                .map(|h| !h.trim().is_empty())
                .unwrap_or(false);
            if already_hashed {
                // Rescan of an existing hashed row: no auto delete/flag/absorb (#74 B1)
                if let Err(e) = db.update_file_phash(*file_id, hash) {
                    eprintln!("Failed to write phash for file_id {}: {}", file_id, e);
                }
                outcomes.push((*file_id, PhashApplyOutcome::Written));
            } else {
                // Write phash first so missing reattach can match size+phash (#74 B2)
                if let Err(e) = db.update_file_phash(*file_id, hash) {
                    eprintln!("Failed to write phash for file_id {}: {}", file_id, e);
                }

                // Reattach before near-phash dedup so missing keepers are not deleted/suppressed
                match db.absorb_provisional_into_missing(*file_id) {
                    Ok(Some(survivor_id)) => {
                        eprintln!(
                            "phash: absorbed provisional file_id {} into missing file_id {}",
                            file_id, survivor_id
                        );
                        outcomes.push((*file_id, PhashApplyOutcome::Written));
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!(
                            "phash: absorb into missing failed for file_id {}: {}",
                            file_id, e
                        );
                    }
                }

                let allow_tombstone = !db.has_metadata_row(*file_id).unwrap_or(true);
                match apply_near_phash_policy(
                    db,
                    *file_id,
                    hash,
                    suppressions,
                    max_distance,
                    allow_tombstone,
                ) {
                    Ok(Some(NearPhashDecision::Exact {
                        victim_id,
                        keeper_id,
                        distance,
                        path,
                    })) if victim_id == *file_id => {
                        outcomes.push((
                            *file_id,
                            PhashApplyOutcome::SkippedDuplicate {
                                keeper_id,
                                distance,
                                path,
                            },
                        ));
                        continue;
                    }
                    Ok(Some(NearPhashDecision::Suspected {
                        victim_id,
                        keeper_id,
                        distance,
                    })) if victim_id == *file_id => {
                        outcomes.push((
                            *file_id,
                            PhashApplyOutcome::SuspectedDuplicate {
                                keeper_id,
                                distance,
                            },
                        ));
                        continue;
                    }
                    Ok(Some(NearPhashDecision::Tombstoned {
                        victim_id,
                        keeper_id,
                        path,
                    })) if victim_id == *file_id => {
                        outcomes.push((
                            *file_id,
                            PhashApplyOutcome::Tombstoned { keeper_id, path },
                        ));
                        continue;
                    }
                    Ok(Some(NearPhashDecision::Exact { .. }))
                    | Ok(Some(NearPhashDecision::Suspected { .. }))
                    | Ok(Some(NearPhashDecision::Tombstoned { .. }))
                    | Ok(None) => {
                        outcomes.push((*file_id, PhashApplyOutcome::Written));
                    }
                    Err(e) => {
                        eprintln!(
                            "phash dedup failed for file_id {}: {:#} (batch continues)",
                            file_id, e
                        );
                        outcomes.push((*file_id, PhashApplyOutcome::Written));
                    }
                }
            }
        } else {
            outcomes.push((*file_id, PhashApplyOutcome::NoHash));
        }

        match db.get_file_by_id(*file_id) {
            Ok(file) => {
                if file.status == file_status::processing {
                    let next = file_status::after_transient_work(file_status::processing);
                    if let Err(e) = db.update_file_status(*file_id, next) {
                        eprintln!(
                            "Failed to clear processing for file_id {}: {}",
                            file_id, e
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("Failed to read file_id {} after phash: {}", file_id, e);
            }
        }
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[allow(non_upper_case_globals)]
    const test_near_phash_max_distance: u32 = phash::default_near_phash_max_distance;

    fn open_memory_db() -> Database {
        Database::new(":memory:").expect("open memory db")
    }

    /// Path of a file that is there: others are only duplicates of such a file
    fn on_disk(name: &str) -> String {
        let path = crate::test_dir().join(name);
        fs::write(&path, name).expect("write");
        path.to_str().expect("utf8").to_string()
    }

    fn ffmpeg_command() -> Command {
        let mut cmd = Command::new("ffmpeg");
        // Match ffmpeg.rs: pin cwd so Windows Chocolatey shim survives parallel chdir tests
        let _ = cmd.current_dir(std::env::temp_dir());
        cmd
    }

    fn make_test_clip(dir: &Path) -> PathBuf {
        let video = dir.join("sample.mp4");
        let status = ffmpeg_command()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=10",
                "-t",
                "2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&video)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success());
        video
    }

    #[test]
    fn is_video_path_accepts_common_extensions() {
        assert!(is_video_path(Path::new("/tmp/a.mp4")));
        assert!(is_video_path(Path::new("/tmp/a.MKV")));
        assert!(!is_video_path(Path::new("/tmp/a.txt")));
        assert!(!is_video_path(Path::new("/tmp/noext")));
    }

    fn walk(dir: &Path, options: &ScanWalkOptions) -> ScanWalk {
        scan_directories_with_options(&[dir.to_string_lossy().to_string()], options)
    }

    /// Scanning a whole drive must not bring deleted videos back
    #[test]
    fn deleted_videos_in_the_recycle_bin_are_not_found() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["$RECYCLE.BIN/S-1-5-21", "$Recycle.Bin", ".Trashes/501", "ok"] {
            let folder = dir.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("a.mp4"), b"a").unwrap();
            let kept = folder.ends_with("ok");
            assert_eq!(is_video_path(&folder.join("a.mp4")), kept, "{folder:?}");
        }
        let files = walk(dir.path(), &ScanWalkOptions::default()).files;
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(files[0].path.ends_with("ok/a.mp4"));
    }

    #[test]
    fn scan_directory_respects_exclude_patterns() {
        let dir = unique_cover_dir("exclude_walk");
        let keep = dir.join("keep.mp4");
        let nested = dir.join("samples");
        fs::create_dir_all(&nested).unwrap();
        let sample = nested.join("x.mp4");
        fs::write(&keep, b"a").unwrap();
        fs::write(&sample, b"c").unwrap();
        let tmp_video = dir.join("wip.tmp.mp4");
        fs::write(&tmp_video, b"d").unwrap();

        let options = ScanWalkOptions {
            exclude_patterns: vec![
                "**/samples/**".to_string(),
                "*.tmp.mp4".to_string(),
            ],
        };
        let files = walk(&dir, &options).files;
        let names: Vec<_> = files
            .iter()
            .filter_map(|f| f.path.file_name().and_then(|n| n.to_str()))
            .collect();
        assert!(names.contains(&"keep.mp4"));
        assert!(!names.iter().any(|n| *n == "x.mp4"));
        assert!(!names.iter().any(|n| *n == "wip.tmp.mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn one_unreadable_file_does_not_drop_the_whole_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_cover_dir("unreadable");
        let locked = dir.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(dir.join("a.mp4"), b"a").unwrap();
        fs::write(locked.join("b.mp4"), b"b").unwrap();
        fs::write(dir.join("z.mp4"), b"z").unwrap();
        // Listable, but nothing inside can be read
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
        let found = walk(&dir, &ScanWalkOptions::default());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(found.unreadable.len(), 1, "{:?}", found.unreadable);
        assert!(!found.cut_short, "no access is not going to change");
        assert!(walk(&dir.join("unplugged"), &ScanWalkOptions::default()).cut_short);
        let names: Vec<_> = found
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        for good in ["a.mp4", "z.mp4"] {
            assert!(names.iter().any(|n| n == good), "{good} missing from {names:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_scanned_skips_unchanged_unless_force() {
        let dir = unique_cover_dir("filter_rescan");
        let db_path = dir.join("t.db");
        let db = Database::new(db_path.to_str().unwrap()).unwrap();
        let path = dir.join("a.mp4");
        fs::write(&path, b"hello").unwrap();
        let size = fs::metadata(&path).unwrap().len();
        let mtime = fs::metadata(&path)
            .unwrap()
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok());
        // Ready + stored phash: only-new may skip this unchanged row
        db.upsert_file_with_mtime(
            path.to_str().unwrap(),
            size,
            Some("0123456789abcdef".into()),
            mtime,
        )
        .unwrap();

        let scanned = vec![ScannedFile {
            path: path.clone(),
            size,
            mtime,
        }];
        let only_new = filter_scanned_for_rescan_mode(&db, &scanned, false).unwrap();
        assert!(only_new.is_empty());
        let forced = filter_scanned_for_rescan_mode(&db, &scanned, true).unwrap();
        assert_eq!(forced.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_scanned_keeps_missing_for_ready_restore() {
        // External drive unplug/replug: size/mtime unchanged but status missing (#96 B3)
        let dir = unique_cover_dir("filter_missing");
        let db_path = dir.join("t.db");
        let db = Database::new(db_path.to_str().unwrap()).unwrap();
        let path = dir.join("drive.mp4");
        fs::write(&path, b"hello").unwrap();
        let size = fs::metadata(&path).unwrap().len();
        let mtime = fs::metadata(&path)
            .unwrap()
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok());
        let (file_id, _) = db
            .upsert_file_with_mtime(
                path.to_str().unwrap(),
                size,
                Some("fedcba9876543210".into()),
                mtime,
            )
            .unwrap();
        db.update_file_status(file_id, file_status::missing)
            .unwrap();

        let scanned = vec![ScannedFile {
            path: path.clone(),
            size,
            mtime,
        }];
        let kept = filter_scanned_for_rescan_mode(&db, &scanned, false).unwrap();
        assert_eq!(kept.len(), 1, "missing rows must not be filtered as only-new");

        let (imported, jobs) = import_files_pending_phash(
            &db,
            &kept,
            None,
            false,
        )
        .expect("import");
        assert_eq!(imported.len(), 1);
        assert!(jobs.is_empty());
        let row = db.get_file_by_id(file_id).unwrap();
        assert_eq!(
            row.status,
            file_status::ready,
            "upsert must restore missing→ready"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_compute_phash_false_leaves_ready_not_processing() {
        // Disabled phash must never leave new rows stuck in processing (#96 B2)
        let db = open_memory_db();
        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/no-phash-scan.mp4"),
            size: 42,
            mtime: Some(1),
        }];
        let (imported, jobs) = import_files_pending_phash(
            &db,
            &scanned,
            None,
            false,
        )
        .expect("import");
        assert_eq!(imported.len(), 1);
        assert!(jobs.is_empty(), "no phash jobs when compute_phash=false");
        let row = db.get_file_by_id(imported[0].file_id).unwrap();
        assert_eq!(row.status, file_status::ready);
        assert!(row.phash.as_ref().map(|h| h.is_empty()).unwrap_or(true));
    }

    #[test]
    fn import_compute_phash_false_clears_stuck_processing() {
        let db = open_memory_db();
        let (file_id, _) = db
            .upsert_file("/tmp/stuck-processing.mp4", 9, None)
            .unwrap();
        db.update_file_status(file_id, file_status::processing)
            .unwrap();
        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/stuck-processing.mp4"),
            size: 9,
            mtime: None,
        }];
        let (imported, jobs) = import_files_pending_phash(
            &db,
            &scanned,
            None,
            false,
        )
        .expect("import");
        assert_eq!(imported.len(), 1);
        assert!(jobs.is_empty());
        let row = db.get_file_by_id(file_id).unwrap();
        assert_eq!(row.status, file_status::ready);
    }

    #[test]
    fn cover_ensure_skips_existing_and_attempts_when_empty() {
        assert_eq!(
            decide_cover_ensure(Some("https://img/x.jpg")),
            CoverEnsureDecision::SkipExisting
        );
        assert_eq!(
            decide_cover_ensure(Some("  /tmp/cover.jpg  ")),
            CoverEnsureDecision::SkipExisting
        );
        assert_eq!(
            decide_cover_ensure(Some("")),
            CoverEnsureDecision::AttemptExtract
        );
        assert_eq!(
            decide_cover_ensure(Some("   ")),
            CoverEnsureDecision::AttemptExtract
        );
        assert_eq!(
            decide_cover_ensure(None),
            CoverEnsureDecision::AttemptExtract
        );
        assert!(cover_image_already_present(Some("/a.jpg")));
        assert!(!cover_image_already_present(None));
        assert!(!cover_image_already_present(Some("")));
    }

    fn unique_cover_dir(label: &str) -> PathBuf {
        let dir = crate::test_dir().join(format!(
            "idam-cover-{}-{}",
            label,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("cover dir");
        dir
    }

    #[test]
    fn try_ensure_scan_cover_does_not_overwrite_existing() {
        let db = open_memory_db();
        let cover_dir = unique_cover_dir("keep");
        let file_id = db
            .insert_file("/tmp/cover-keep.mp4", 1, None)
            .expect("insert");
        db.update_metadata(&crate::database::Metadata {
            file_id,
            title: Some("Has Cover".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: Some("https://cdn/existing.jpg".into()),
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("seed cover");

        let outcome = try_ensure_scan_cover_with(&db, file_id, &cover_dir, |_v, _o| {
            panic!("extract must not run when cover exists");
        });
        assert_eq!(outcome, ScanCoverOutcome::SkippedExisting);
        let meta = db.get_metadata(file_id).expect("meta").expect("row");
        assert_eq!(
            meta.cover_image.as_deref(),
            Some("https://cdn/existing.jpg")
        );
        assert_eq!(meta.title.as_deref(), Some("Has Cover"));
        let _ = fs::remove_dir_all(&cover_dir);
    }

    #[test]
    fn try_ensure_scan_cover_failure_does_not_abort_and_leaves_empty() {
        let db = open_memory_db();
        let cover_dir = unique_cover_dir("fail");
        let file_id = db
            .insert_file("/tmp/cover-fail.mp4", 1, None)
            .expect("insert");

        let outcome = try_ensure_scan_cover_with(&db, file_id, &cover_dir, |_v, _o| {
            anyhow::bail!("simulated ffmpeg failure")
        });
        match outcome {
            ScanCoverOutcome::Failed(msg) => {
                assert!(msg.contains("simulated ffmpeg failure"), "msg={msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(db.get_metadata(file_id).expect("meta").is_none());
        let leftovers: Vec<_> = fs::read_dir(&cover_dir)
            .expect("read cover dir")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("cover_{file_id}_"))
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed extract must not leave residual staging files: {leftovers:?}"
        );

        let shared = Arc::new(Mutex::new(open_memory_db()));
        let batch_id = {
            let guard = shared.lock().unwrap();
            guard
                .insert_file("/tmp/cover-batch-fail.mp4", 1, None)
                .expect("insert")
        };
        let batch_dir = unique_cover_dir("batch-fail");
        let batch = ensure_scan_covers(
            &shared,
            &[batch_id],
            &batch_dir,
            MediaGenOptions::default(),
        );
        assert_eq!(batch.len(), 1);
        assert!(matches!(batch[0].1, ScanCoverOutcome::Failed(_)));
        let _ = fs::remove_dir_all(&cover_dir);
        let _ = fs::remove_dir_all(&batch_dir);
    }

    #[test]
    fn ensure_scan_covers_skips_when_disk_space_insufficient() {
        let shared = Arc::new(Mutex::new(open_memory_db()));
        let dir = unique_cover_dir("disk-skip");
        let video = dir.join("clip.mp4");
        fs::write(&video, b"fake-video").unwrap();
        let file_id = {
            let guard = shared.lock().unwrap();
            guard
                .insert_file(video.to_str().unwrap(), 1, None)
                .expect("insert")
        };
        let cover_dir = dir.join("covers");
        let options = MediaGenOptions {
            min_free_disk_mb: 500,
            thumbnail_density: crate::settings::ThumbnailDensity::Medium,
        };
        let outcomes = ensure_scan_covers_with_probe(
            &shared,
            &[file_id],
            &cover_dir,
            options,
            |_| Ok(10 * disk_space::bytes_per_mib),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0].1 {
            ScanCoverOutcome::Failed(msg) => {
                assert!(msg.contains("磁碟剩餘空間不足"), "got {msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(
            !cover_dir.exists() || fs::read_dir(&cover_dir).unwrap().next().is_none(),
            "must not leave cover staging files"
        );
        let logs = {
            let guard = shared.lock().unwrap();
            guard
                .list_error_logs_filtered(10, Some("warn"))
                .expect("logs")
        };
        assert!(
            logs.iter().any(|e| e.category == disk_space_error_category
                && e.message.contains("磁碟剩餘空間不足")),
            "expected disk warn ErrorLog got {logs:?}"
        );
        let meta = {
            let guard = shared.lock().unwrap();
            guard.get_metadata(file_id).expect("meta")
        };
        assert!(
            meta.and_then(|m| m.cover_image).is_none(),
            "cover must stay empty when skipped"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_scan_sprites_skips_when_disk_space_insufficient() {
        let shared = Arc::new(Mutex::new(open_memory_db()));
        let dir = unique_cover_dir("sprite-disk-skip");
        let video = dir.join("clip.mp4");
        fs::write(&video, b"fake-video").unwrap();
        let file_id = {
            let guard = shared.lock().unwrap();
            guard
                .insert_file(video.to_str().unwrap(), 1, None)
                .expect("insert")
        };
        let sprite_dir = dir.join("sprites");
        let options = MediaGenOptions {
            min_free_disk_mb: 500,
            thumbnail_density: crate::settings::ThumbnailDensity::Low,
        };
        let outcomes = ensure_scan_sprites_with_probe(
            &shared,
            &[file_id],
            &sprite_dir,
            false,
            options,
            |_| Ok(0),
        );
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0].1, ScanSpriteOutcome::Failed(_)));
        assert!(
            !sprite_dir.exists() || fs::read_dir(&sprite_dir).unwrap().next().is_none(),
            "must not leave sprite / vtt half-files"
        );
        let logs = {
            let guard = shared.lock().unwrap();
            guard
                .list_error_logs_filtered(10, Some("warn"))
                .expect("logs")
        };
        assert!(
            logs.iter()
                .any(|e| e.category == disk_space_error_category && e.level == "warn"),
            "expected disk warn ErrorLog got {logs:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_ensure_scan_cover_writes_when_missing() {
        let db = open_memory_db();
        let dir = unique_cover_dir("write");
        let video = make_test_clip(&dir);
        let file_id = db
            .insert_file(video.to_str().unwrap(), 1, None)
            .expect("insert");
        let cover_dir = dir.join("covers");

        let outcome = try_ensure_scan_cover(&db, file_id, &cover_dir);
        let path = match outcome {
            ScanCoverOutcome::Written(p) => p,
            other => panic!("expected Written, got {other:?}"),
        };
        assert!(Path::new(&path).is_file(), "cover file missing: {path}");
        assert!(
            std::fs::metadata(&path).unwrap().len() > 0,
            "cover must be non-empty"
        );
        let meta = db.get_metadata(file_id).expect("meta").expect("row");
        assert_eq!(meta.cover_image.as_deref(), Some(path.as_str()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skip_deletes_only_own_staging_not_db_cover_file() {
        let db = open_memory_db();
        let cover_dir = unique_cover_dir("skip-own");
        let file_id = db
            .insert_file("/tmp/cover-skip-own.mp4", 1, None)
            .expect("insert");

        // First winner: unique cover already committed in DB
        let kept = cover_dir.join("cover_kept_by_first_task.jpg");
        fs::write(&kept, b"first-task-cover-bytes").expect("write kept");
        assert!(db
            .set_cover_image_if_empty(file_id, kept.to_str().unwrap())
            .expect("set"));

        // Late task extracts to its own staging path then loses the race
        let staging = unique_cover_staging_path(&cover_dir, file_id);
        fs::write(&staging, b"late-task-cover-bytes").expect("write staging");
        assert_ne!(staging, kept);

        let outcome = finalize_cover_staging_file(&db, file_id, &staging);
        assert_eq!(outcome, ScanCoverOutcome::SkippedExisting);
        assert!(
            kept.is_file(),
            "DB-pointed cover must survive a later skip"
        );
        assert_eq!(
            fs::read(&kept).expect("read kept"),
            b"first-task-cover-bytes"
        );
        assert!(
            !staging.exists(),
            "late task must delete only its own staging file"
        );
        let meta = db.get_metadata(file_id).expect("meta").expect("row");
        assert_eq!(meta.cover_image.as_deref(), kept.to_str());
        let _ = fs::remove_dir_all(&cover_dir);
    }

    #[test]
    fn write_scan_cover_preserves_sprite_and_skips_race_cover() {
        let db = open_memory_db();
        let file_id = db
            .insert_file("/tmp/cover-race.mp4", 1, None)
            .expect("insert");
        db.update_metadata(&crate::database::Metadata {
            file_id,
            title: Some("T".into()),
            studio: Some("S".into()),
            release_date: None,
            summary: Some("sum".into()),
            cover_image: None,
            sprite_sheet_path: Some("/data/sprite_1.vtt".into()),
            source_type: Some("scraped".into()),
        })
        .expect("seed sprite");

        let written = write_scan_cover_if_empty(&db, file_id, "/app/covers/cover_1.jpg")
            .expect("write");
        assert!(matches!(written, ScanCoverOutcome::Written(_)));
        let meta = db.get_metadata(file_id).expect("meta").expect("row");
        assert_eq!(meta.cover_image.as_deref(), Some("/app/covers/cover_1.jpg"));
        assert_eq!(meta.sprite_sheet_path.as_deref(), Some("/data/sprite_1.vtt"));
        assert_eq!(meta.title.as_deref(), Some("T"));
        assert_eq!(meta.studio.as_deref(), Some("S"));
        assert_eq!(meta.summary.as_deref(), Some("sum"));
        assert_eq!(meta.source_type.as_deref(), Some("scraped"));

        // Race: cover filled before our write lands
        let skipped = write_scan_cover_if_empty(&db, file_id, "/app/covers/other.jpg")
            .expect("skip");
        assert_eq!(skipped, ScanCoverOutcome::SkippedExisting);
        let meta = db.get_metadata(file_id).expect("meta").expect("row");
        assert_eq!(meta.cover_image.as_deref(), Some("/app/covers/cover_1.jpg"));
        assert_eq!(meta.sprite_sheet_path.as_deref(), Some("/data/sprite_1.vtt"));
    }

    #[test]
    fn short_clip_cover_seek_uses_clamped_timestamp() {
        // 2s clip → seek 0.2s; make_test_clip is 2 seconds
        assert!((crate::ffmpeg::cover_seek_timestamp(Some(2.0)) - 0.2).abs() < 1e-9);
        let db = open_memory_db();
        let dir = unique_cover_dir("short");
        // Very short clip (~0.5s) so seek is duration*0.1 < 1.0
        let video = dir.join("short.mp4");
        let status = ffmpeg_command()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=10",
                "-t",
                "0.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&video)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success());
        let file_id = db
            .insert_file(video.to_str().unwrap(), 1, None)
            .expect("insert");
        let cover_dir = dir.join("covers");
        let outcome = try_ensure_scan_cover(&db, file_id, &cover_dir);
        assert!(
            matches!(outcome, ScanCoverOutcome::Written(_)),
            "short clip cover failed: {outcome:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_same_path_twice_does_not_double_insert() {
        let db = open_memory_db();
        let scanned = vec![
            ScannedFile {
                path: PathBuf::from("/tmp/path-once.mp4"),
                size: 10,
                mtime: None,
            },
            ScannedFile {
                path: PathBuf::from("/tmp/path-once.mp4"),
                size: 20,
                mtime: None,
            },
        ];
        let (imported, jobs) = import_files_pending_phash(&db, &scanned, None, true).expect("import");
        assert_eq!(imported.len(), 2, "both upserts report the same path");
        assert_eq!(imported[0].file_id, imported[1].file_id);
        assert!(imported[0].is_new);
        assert!(!imported[1].is_new);
        assert_eq!(db.count_files().expect("count"), 1);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].file_id, imported[0].file_id);
    }

    #[test]
    fn import_size_growth_clears_stale_hash_and_requeues() {
        let db = open_memory_db();
        let path = PathBuf::from("/tmp/grow-clear-phash.mp4");
        let (first, _) = import_files_pending_phash(
            &db,
            &[ScannedFile {
                path: path.clone(),
                size: 100,
                mtime: Some(1),
            }],
            None,
            true,
        )
        .expect("first");
        let file_id = first[0].file_id;
        let hash = |value: &str| {
            let results = [(file_id, Some(value.to_string()))];
            write_phashes(&db, &results, None, test_near_phash_max_distance).expect("hash");
        };
        hash("aaaaaaaaaaaaaaaa");

        let (second, jobs) = import_files_pending_phash(
            &db,
            &[ScannedFile {
                path,
                size: 200,
                mtime: Some(2),
            }],
            None,
            true,
        )
        .expect("grown");
        assert_eq!(second[0].file_id, file_id);
        let row = db.get_file_by_id(file_id).expect("row");
        assert_eq!(row.size, 200);
        assert!(row.phash.is_none(), "stale phash cleared on size change");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].file_id, file_id);
        hash("bbbbbbbbbbbbbbbb");
        let row = db.get_file_by_id(file_id).expect("row");
        assert_eq!(row.phash.as_deref(), Some("bbbbbbbbbbbbbbbb"));
        assert_eq!(db.count_files().expect("count"), 1);
    }

    #[test]
    fn write_phashes_skips_exact_duplicate_and_keeps_existing() {
        let db = open_memory_db();
        let supp = PathSuppression::new(Duration::from_secs(60));
        let keeper = db
            .insert_file(
                &on_disk("write-keeper.mp4"),
                1,
                Some("ffffffffffffffff".into()),
            )
            .expect("keeper");
        let provisional = db
            .insert_file("/tmp/write-dup.mp4", 2, None)
            .expect("provisional");
        db.update_file_status(provisional, file_status::processing)
            .expect("processing");

        let results = vec![(provisional, Some("ffffffffffffffff".to_string()))];
        let outcomes = write_phashes(
            &db,
            &results,
            Some(&supp),
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0].1 {
            PhashApplyOutcome::SkippedDuplicate {
                keeper_id,
                distance,
                path,
            } => {
                assert_eq!(*keeper_id, keeper);
                assert_eq!(*distance, 0);
                assert_eq!(path, Path::new("/tmp/write-dup.mp4"));
                assert!(supp.is_suppressed(path));
            }
            other => panic!("expected SkippedDuplicate, got {:?}", other),
        }
        assert_eq!(db.count_files().expect("count"), 1);
        assert!(db.get_file_by_id(keeper).is_ok());
        assert!(db.get_file_by_id(provisional).is_err());

        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/write-dup.mp4"),
            size: 3,
            mtime: None,
        }];
        let (imp, _) = import_files_pending_phash(&db,
            &scanned,
            Some(&supp),
            true,
        )
        .expect("re");
        assert!(imp.is_empty());
        assert_eq!(db.count_files().expect("count"), 1);
    }

    #[test]
    fn write_phashes_marks_near_as_suspected_not_auto_skip() {
        let db = open_memory_db();
        let supp = PathSuppression::new(Duration::from_secs(60));
        let keeper = db
            .insert_file(
                &on_disk("write-keeper-near.mp4"),
                1,
                Some("ffffffffffffffff".into()),
            )
            .expect("keeper");
        let provisional = db
            .insert_file("/tmp/write-near.mp4", 2, None)
            .expect("provisional");
        db.update_file_status(provisional, file_status::processing)
            .expect("processing");

        // distance 2 (flip 2 bits) → suspected
        let results = vec![(provisional, Some("fffffffffffffffc".to_string()))];
        let outcomes = write_phashes(
            &db,
            &results,
            Some(&supp),
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0].1 {
            PhashApplyOutcome::SuspectedDuplicate {
                keeper_id,
                distance,
            } => {
                assert_eq!(*keeper_id, keeper);
                assert_eq!(*distance, 2);
            }
            other => panic!("expected SuspectedDuplicate, got {:?}", other),
        }
        assert_eq!(db.count_files().expect("count"), 2);
        let row = db.get_file_by_id(provisional).expect("kept");
        assert_eq!(row.status, file_status::suspected_duplicate);
        assert_eq!(row.phash.as_deref(), Some("fffffffffffffffc"));
        assert!(
            !supp.is_suppressed(Path::new("/tmp/write-near.mp4")),
            "suspected must not PathSuppress"
        );
    }

    #[test]
    fn write_phashes_identical_reencoded_different_cases() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("case-keeper.mp4"),
                1,
                Some("0000000000000000".into()),
            )
            .expect("keeper");

        // identical → exact skip
        let identical = db
            .insert_file("/tmp/case-identical.mp4", 2, None)
            .expect("id");
        let out = write_phashes(
            &db,
            &[(identical, Some("0000000000000000".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("identical");
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { distance: 0, .. }
        ));
        assert!(db.get_file_by_id(identical).is_err());

        // re-encoded style (distance 3) → suspected
        let reenc = db.insert_file("/tmp/case-reenc.mp4", 3, None).expect("re");
        let out = write_phashes(
            &db,
            &[(reenc, Some("0000000000000007".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("reenc");
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SuspectedDuplicate {
                distance: 3,
                ..
            }
        ));
        assert_eq!(
            db.get_file_by_id(reenc).unwrap().status,
            file_status::suspected_duplicate
        );

        // different clip (distance 16) → written distinct
        let different = db
            .insert_file("/tmp/case-different.mp4", 4, None)
            .expect("diff");
        let out = write_phashes(
            &db,
            &[(different, Some("000000000000ffff".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("diff");
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
        assert_eq!(
            db.get_file_by_id(different).unwrap().status,
            file_status::ready
        );
        assert!(db.get_file_by_id(keeper).is_ok());
    }

    #[test]
    fn write_phashes_keeps_far_hashes() {
        let db = open_memory_db();
        let a = db
            .insert_file(
                &on_disk("far-a.mp4"),
                1,
                Some("0000000000000000".into()),
            )
            .expect("a");
        let b = db.insert_file("/tmp/far-b.mp4", 2, None).expect("b");
        let outcomes = write_phashes(
            &db,
            &[(b, Some("000000000000ffff".to_string()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(outcomes[0].1, PhashApplyOutcome::Written);
        assert_eq!(db.count_files().expect("count"), 2);
        assert_eq!(
            db.get_file_by_id(b).unwrap().phash.as_deref(),
            Some("000000000000ffff")
        );
        assert_eq!(
            db.get_file_by_id(a).unwrap().phash.as_deref(),
            Some("0000000000000000")
        );
    }

    #[test]
    fn import_records_phash_when_computable() {
        if !crate::ffmpeg::check_ffmpeg_available() {
            eprintln!("skip: ffmpeg unavailable");
            return;
        }

        let dir = crate::test_dir().join(format!(
            "idam-scan-phash-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let video = make_test_clip(&dir);

        let db = open_memory_db();
        let size = fs::metadata(&video).unwrap().len();
        let scanned = vec![ScannedFile {
            path: video.clone(),
            size,
            mtime: None,
        }];

        let (imported, jobs) = import_files_pending_phash(&db, &scanned, None, true).expect("import");
        assert_eq!(imported.len(), 1);
        assert!(imported[0].is_new);
        assert_eq!(jobs.len(), 1);

        let results = compute_phash_jobs(jobs);
        write_phashes(&db, &results, None, test_near_phash_max_distance).expect("write");

        let record = db.get_file_by_id(imported[0].file_id).expect("get file");
        let hash = record.phash.expect("phash should be set");
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_continues_when_phash_fails() {
        let db = open_memory_db();
        let missing = PathBuf::from("/tmp/idam-missing-for-phash-scan.mp4");
        let scanned = vec![ScannedFile {
            path: missing,
            size: 1,
            mtime: None,
        }];

        let (imported, jobs) = import_files_pending_phash(&db, &scanned, None, true).expect("import");
        assert_eq!(imported.len(), 1);
        assert_eq!(jobs.len(), 1);

        let mut record = db.get_file_by_id(imported[0].file_id).expect("get file");
        assert!(record.phash.is_none());
        assert_eq!(record.status, crate::file_status::processing);

        let results = compute_phash_jobs(jobs);
        write_phashes(&db, &results, None, test_near_phash_max_distance).expect("write");

        record = db.get_file_by_id(imported[0].file_id).expect("get file");
        assert!(record.phash.is_none());
        assert_eq!(record.status, crate::file_status::ready);
    }

    #[test]
    fn scrape_failed_survives_full_import_phash_path() {
        let db = open_memory_db();
        let path = "/tmp/idam-scrape-failed-phash-rescan.mp4";
        let file_id = db.insert_file(path, 10, None).expect("insert");
        db.update_file_status(file_id, crate::file_status::scrape_failed)
            .expect("mark scrape_failed");
        assert!(db.get_file_by_id(file_id).unwrap().phash.is_none());

        let scanned = vec![ScannedFile {
            path: PathBuf::from(path),
            size: 11,
            mtime: None,
        }];
        let (imported, jobs) = import_files_pending_phash(&db, &scanned, None, true).expect("import");
        assert_eq!(imported.len(), 1);
        assert!(!imported[0].is_new);
        assert_eq!(jobs.len(), 1);

        let mid = db.get_file_by_id(imported[0].file_id).expect("mid");
        assert_eq!(
            mid.status,
            crate::file_status::scrape_failed,
            "must not enter processing solely for phash"
        );

        let results = compute_phash_jobs(jobs);
        write_phashes(&db, &results, None, test_near_phash_max_distance).expect("write");

        let after = db.get_file_by_id(imported[0].file_id).expect("after");
        assert_eq!(
            after.status,
            crate::file_status::scrape_failed,
            "phash completion must not promote scrape_failed to ready"
        );
        assert!(after.phash.is_none(), "missing file yields no phash");
        assert_eq!(after.size, 11);
    }

    #[test]
    fn rescan_skips_phash_job_when_hash_already_stored() {
        let db = open_memory_db();
        db.insert_file("/tmp/already.mp4", 10, Some("1122334455667788".into()))
            .expect("seed");

        // Same size: COALESCE keeps the stored hash and no new phash job
        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/already.mp4"),
            size: 10,
            mtime: None,
        }];
        let (imported, jobs) = import_files_pending_phash(&db, &scanned, None, true).expect("import");
        assert_eq!(imported.len(), 1);
        assert!(!imported[0].is_new);
        assert!(jobs.is_empty());
        let record = db.get_file_by_id(imported[0].file_id).expect("get");
        assert_eq!(record.phash.as_deref(), Some("1122334455667788"));
    }

    #[test]
    fn phash_batch_size_defaults_and_clamps() {
        assert_eq!(phash_batch_size_from_value(None), 1);
        assert_eq!(phash_batch_size_from_value(Some("3")), 3);
        assert_eq!(phash_batch_size_from_value(Some("0")), 1);
        assert_eq!(phash_batch_size_from_value(Some("nope")), 1);
        assert_eq!(phash_batch_size_from_value(Some("-1")), 1);
        assert_eq!(phash_batch_size_from_value(Some("")), 1);
        assert_eq!(phash_batch_size_from_value(Some("   ")), 1);
    }

    #[test]
    fn scan_phash_terminal_progress_finished_vs_failed() {
        let ok = scan_phash_terminal_progress(4, 4, false);
        assert_eq!(ok.phase, "finished");
        assert_eq!(ok.completed, 4);
        assert_eq!(ok.total, 4);
        assert!(ok.current_path.is_none());

        let fail = scan_phash_terminal_progress(2, 5, true);
        assert_eq!(fail.phase, "failed");
        assert_eq!(fail.completed, 2);
        assert_eq!(fail.total, 5);
    }

    #[test]
    fn spawn_join_failure_uses_failed_terminal_progress() {
        // Mirrors commands.rs when spawn_blocking JoinError returns early:
        // still emit phase=failed with the last known completed count.
        let completed = 1usize;
        let total = 4usize;
        let event = scan_phash_terminal_progress(completed, total, true);
        assert_eq!(event.phase, "failed");
        assert_eq!(event.completed, completed);
        assert_eq!(event.total, total);
        assert!(event.current_path.is_none());
        assert!(event.file_id.is_none());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn batch_write_error_still_yields_failed_terminal_progress() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        let dir = crate::test_dir().join(format!(
            "idam-batch-fail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("clip.mp4");
        fs::write(&path, b"x").expect("write");
        fs::write(
            PathBuf::from(format!("{}.phash", path.display())),
            "aaaaaaaaaaaaaaaa",
        )
        .expect("sidecar");

        let db = Arc::new(Mutex::new(open_memory_db()));
        let scanned = vec![ScannedFile {
            path: path.clone(),
            size: 1,
            mtime: None,
        }];
        let (_, jobs) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true)
                .expect("import")
        };
        assert_eq!(jobs.len(), 1);

        // Poison the mutex so write_phashes cannot lock (simulates batch failure).
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = db.lock().expect("lock before poison");
            panic!("poison db for batch failure test");
        }));

        let mut completed = 0usize;
        let total = jobs.len();
        let outcome = process_phash_jobs_in_batches(
            &db,
            &jobs,
            None,
            test_near_phash_max_distance,
            1,
            |progress| {
                completed = progress.completed;
            },
        );
        assert!(outcome.is_err(), "poisoned db must fail batch write");

        // Same terminal emit path finish_scan_import uses on Err.
        let terminal = scan_phash_terminal_progress(completed, total, true);
        assert_eq!(terminal.phase, "failed");
        assert_eq!(terminal.total, total);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn batched_phash_writes_before_all_jobs_finish() {
        let dir = crate::test_dir().join(format!(
            "idam-batch-phash-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let a = dir.join("a.mp4");
        let b = dir.join("b.mp4");
        fs::write(&a, b"a").expect("write a");
        fs::write(&b, b"b").expect("write b");
        fs::write(PathBuf::from(format!("{}.phash", a.display())), "aaaaaaaaaaaaaaaa")
            .expect("sidecar a");
        fs::write(PathBuf::from(format!("{}.phash", b.display())), "bbbbbbbbbbbbbbbb")
            .expect("sidecar b");

        let db = Arc::new(Mutex::new(open_memory_db()));
        let scanned = vec![
            ScannedFile {
                path: a.clone(),
                size: 1,
                mtime: None,
            },
            ScannedFile {
                path: b.clone(),
                size: 1,
                mtime: None,
            },
        ];
        let (imported, jobs) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true)
                .expect("import")
        };
        assert_eq!(imported.len(), 2);
        assert_eq!(jobs.len(), 2);

        let mut saw_partial = false;
        process_phash_jobs_in_batches(
            &db,
            &jobs,
            None,
            test_near_phash_max_distance,
            1,
            |progress| {
                if progress.phase == "after_batch" && progress.completed < progress.total {
                    let guard = db.lock().expect("lock");
                    let first = guard.get_file_by_id(jobs[0].file_id).expect("first");
                    assert!(
                        first
                            .phash
                            .as_ref()
                            .map(|h| !h.trim().is_empty())
                            .unwrap_or(false),
                        "first batch must persist phash before remaining jobs finish"
                    );
                    let second = guard.get_file_by_id(jobs[1].file_id).expect("second");
                    assert!(
                        second
                            .phash
                            .as_ref()
                            .map(|h| h.trim().is_empty())
                            .unwrap_or(true),
                        "later jobs must still lack phash mid-scan"
                    );
                    saw_partial = true;
                }
            },
        )
        .expect("batched");
        assert!(saw_partial);
        assert_eq!(
            db.lock()
                .expect("lock")
                .get_file_by_id(jobs[1].file_id)
                .expect("second final")
                .phash
                .as_deref(),
            Some("bbbbbbbbbbbbbbbb")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn interrupt_then_rescan_skips_already_written_phash() {
        let dir = crate::test_dir().join(format!(
            "idam-interrupt-phash-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let a = dir.join("done.mp4");
        let b = dir.join("pending.mp4");
        fs::write(&a, b"a").expect("write a");
        fs::write(&b, b"b").expect("write b");
        fs::write(PathBuf::from(format!("{}.phash", a.display())), "1111111111111111")
            .expect("sidecar a");
        fs::write(PathBuf::from(format!("{}.phash", b.display())), "2222222222222222")
            .expect("sidecar b");

        let db = Arc::new(Mutex::new(open_memory_db()));
        let scanned = vec![
            ScannedFile {
                path: a.clone(),
                size: 1,
                mtime: None,
            },
            ScannedFile {
                path: b.clone(),
                size: 1,
                mtime: None,
            },
        ];
        let (_, jobs) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true)
                .expect("import")
        };
        assert_eq!(jobs.len(), 2);

        // Simulate interrupt after first batch
        process_phash_jobs_in_batches(
            &db,
            &jobs[..1],
            None,
            test_near_phash_max_distance,
            1,
            |_| {},
        )
        .expect("partial");
        {
            let guard = db.lock().expect("lock");
            assert_eq!(
                guard.get_file_by_id(jobs[0].file_id).unwrap().phash.as_deref(),
                Some("1111111111111111")
            );
            assert!(guard.get_file_by_id(jobs[1].file_id).unwrap().phash.is_none());
            assert_eq!(
                guard.get_file_by_id(jobs[1].file_id).unwrap().status,
                file_status::processing
            );
        }

        // Rescan: already-written row skipped; stuck processing without phash re-queued
        let (_, jobs2) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true)
                .expect("rescan")
        };
        assert_eq!(jobs2.len(), 1);
        assert_eq!(jobs2[0].file_id, jobs[1].file_id);

        process_phash_jobs_in_batches(
            &db,
            &jobs2,
            None,
            test_near_phash_max_distance,
            1,
            |_| {},
        )
        .expect("finish");
        assert_eq!(
            db.lock()
                .expect("lock")
                .get_file_by_id(jobs[1].file_id)
                .unwrap()
                .phash
                .as_deref(),
            Some("2222222222222222")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_interrupted_clears_processing_when_phash_present() {
        let db = open_memory_db();
        let id = db
            .insert_file("/tmp/stuck-hashed.mp4", 1, Some("abcdef0123456789".into()))
            .expect("insert");
        db.update_file_status(id, file_status::processing)
            .expect("stuck");
        let cleared = recover_interrupted_phash_processing(&db).expect("recover");
        assert_eq!(cleared, 1);
        assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::ready);
    }

    #[test]
    fn recover_interrupted_leaves_processing_without_phash() {
        let db = open_memory_db();
        let id = db
            .insert_file("/tmp/stuck-no-hash.mp4", 1, None)
            .expect("insert");
        db.update_file_status(id, file_status::processing)
            .expect("stuck");
        let cleared = recover_interrupted_phash_processing(&db).expect("recover");
        assert_eq!(cleared, 0);
        let row = db.get_file_by_id(id).unwrap();
        assert_eq!(row.status, file_status::processing);
        assert!(row.phash.is_none());
    }

    #[test]
    fn log_interrupted_phash_recovery_failure_writes_error_log() {
        let db = open_memory_db();
        let err = anyhow::anyhow!("simulated recovery boom");
        log_interrupted_phash_recovery_failure(&db, &err);
        let logs = db.list_error_logs(10).expect("list");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].category, "phash");
        assert!(
            logs[0]
                .message
                .contains("interrupted phash processing recovery failed"),
            "message={}",
            logs[0].message
        );
        assert!(logs[0].message.contains("simulated recovery boom"));
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn batched_near_dup_sees_prior_batch_hashes() {
        let dir = crate::test_dir().join(format!(
            "idam-batch-neardup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let keeper = dir.join("keeper.mp4");
        let near = dir.join("near.mp4");
        fs::write(&keeper, b"k").expect("write keeper");
        fs::write(&near, b"n").expect("write near");
        // distance 2 within default threshold 4
        fs::write(
            PathBuf::from(format!("{}.phash", keeper.display())),
            "0000000000000000",
        )
        .expect("sidecar keeper");
        fs::write(
            PathBuf::from(format!("{}.phash", near.display())),
            "0000000000000003",
        )
        .expect("sidecar near");

        let db = Arc::new(Mutex::new(open_memory_db()));
        let scanned = vec![
            ScannedFile {
                path: keeper.clone(),
                size: 1,
                mtime: None,
            },
            ScannedFile {
                path: near.clone(),
                size: 1,
                mtime: None,
            },
        ];
        let (_, jobs) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true)
                .expect("import")
        };
        assert_eq!(jobs.len(), 2);

        let outcomes = process_phash_jobs_in_batches(
            &db,
            &jobs,
            None,
            test_near_phash_max_distance,
            1,
            |_| {},
        )
        .expect("batched");
        assert!(
            outcomes.iter().any(|(_, o)| matches!(
                o,
                PhashApplyOutcome::SuspectedDuplicate { .. }
            )),
            "second batch must near-match first batch hash: {outcomes:?}"
        );
        let near_row = db
            .lock()
            .expect("lock")
            .get_file_by_id(jobs[1].file_id)
            .expect("near");
        assert_eq!(near_row.status, file_status::suspected_duplicate);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phash_compute_does_not_require_db_lock() {
        if !crate::ffmpeg::check_ffmpeg_available() {
            eprintln!("skip: ffmpeg unavailable");
            return;
        }

        let dir = crate::test_dir().join(format!(
            "idam-scan-unlock-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let video = make_test_clip(&dir);
        let size = fs::metadata(&video).unwrap().len();

        let db = Arc::new(Mutex::new(open_memory_db()));
        let scanned = vec![ScannedFile {
            path: video,
            size,
            mtime: None,
        }];

        let (imported, jobs) = {
            let guard = db.lock().expect("lock");
            import_files_pending_phash(&guard, &scanned, None, true).expect("import")
        };
        assert_eq!(jobs.len(), 1);

        let db_held = Arc::clone(&db);
        let hold = std::thread::spawn(move || {
            let _guard = db_held.lock().expect("hold lock");
            std::thread::sleep(Duration::from_millis(200));
        });

        std::thread::sleep(Duration::from_millis(20));
        let started = Instant::now();
        let results = compute_phash_jobs(jobs);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "phash must not block on DB mutex"
        );
        hold.join().expect("holder");

        {
            let guard = db.lock().expect("lock");
            write_phashes(&guard, &results, None, test_near_phash_max_distance).expect("write");
            let record = guard.get_file_by_id(imported[0].file_id).expect("get");
            assert!(record.phash.is_some());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_phashes_acts_only_on_just_phashed_regardless_of_id_order() {
        let db = open_memory_db();
        let older = db
            .insert_file(&on_disk("order-older.mp4"), 1, None)
            .expect("older");
        let newer = db
            .insert_file(&on_disk("order-newer.mp4"), 2, None)
            .expect("newer");
        assert!(newer > older);

        // Exact: newer phashed first (no match yet); older then matches → older deleted.
        // Matched existing newer is never the auto-victim.
        let exact = "aaaaaaaaaaaaaaaa";
        write_phashes(
            &db,
            &[(newer, Some(exact.into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("newer first");
        assert!(db.get_file_by_id(newer).is_ok());
        write_phashes(
            &db,
            &[(older, Some(exact.into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("older second");
        assert!(
            db.get_file_by_id(older).is_err(),
            "just-phashed older provisional deleted"
        );
        assert!(
            db.get_file_by_id(newer).is_ok(),
            "matched existing row never auto-deleted"
        );

        let older2 = db
            .insert_file(&on_disk("order-older2.mp4"), 3, None)
            .expect("older2");
        let newer2 = db
            .insert_file(&on_disk("order-newer2.mp4"), 4, None)
            .expect("newer2");
        let near_a = "0000000000000000";
        let near_b = "000000000000000f"; // distance 4
        write_phashes(
            &db,
            &[(newer2, Some(near_b.into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("near newer first");
        write_phashes(
            &db,
            &[(older2, Some(near_a.into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("near older second");
        // Just-phashed older2 flagged; existing newer2 never auto-flagged
        assert_eq!(
            db.get_file_by_id(older2).unwrap().status,
            file_status::suspected_duplicate
        );
        assert_eq!(
            db.get_pending_suspected_duplicate(older2)
                .unwrap()
                .unwrap()
                .keeper_id,
            newer2
        );
        assert_ne!(
            db.get_file_by_id(newer2).unwrap().status,
            file_status::suspected_duplicate
        );
    }

    #[test]
    fn defensive_is_suspected_of_skips_candidate() {
        let db = open_memory_db();
        let a = db
            .insert_file("/tmp/def-a.mp4", 1, Some("0000000000000000".into()))
            .expect("a");
        let b = db
            .insert_file("/tmp/def-b.mp4", 2, Some("000000000000000f".into()))
            .expect("b");
        db.mark_suspected_duplicate_atomic(b, a, 4)
            .expect("mark");
        assert!(db.is_suspected_of(b, a).unwrap());
        // Finding from A must skip B (already suspected-of A)
        let found = db
            .find_near_phash_duplicate(a, "0000000000000000", test_near_phash_max_distance)
            .expect("find");
        assert!(found.is_none(), "is_suspected_of must hide reverse candidate");
    }

    #[test]
    fn defensive_ignored_pair_skip_on_rescan() {
        let db = open_memory_db();
        let a = db
            .insert_file(&on_disk("ign-a.mp4"), 1, Some("0000000000000000".into()))
            .expect("a");
        let b = db
            .insert_file(&on_disk("ign-b.mp4"), 2, Some("000000000000000f".into()))
            .expect("b");
        db.mark_suspected_duplicate_atomic(b, a, 4).expect("mark");
        db.resolve_suspected_duplicate(b, "ignored").expect("ignore");
        assert!(db.is_ignored_suspected_pair(b, a).unwrap());
        let out = write_phashes(
            &db,
            &[(b, Some("000000000000000f".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("rescan");
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
        assert_eq!(db.get_file_by_id(b).unwrap().status, file_status::ready);
    }

    #[test]
    fn exact_deletes_just_phashed_provisional_keeps_organized_other() {
        let db = open_memory_db();
        let older = db
            .insert_file(&on_disk("org-older.mp4"), 1, None)
            .expect("older");
        let newer = db
            .insert_file(
                &on_disk("org-newer.mp4"),
                2,
                Some("aaaaaaaaaaaaaaaa".into()),
            )
            .expect("newer");
        db.update_metadata(&crate::database::Metadata {
            file_id: newer,
            title: Some("library".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        db.mark_file_organized(newer).expect("organized_at");
        assert!(db.is_organized_file(newer).unwrap());

        let out = write_phashes(
            &db,
            &[(older, Some("aaaaaaaaaaaaaaaa".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(newer).is_ok(), "organized other must survive");
        assert!(db.get_file_by_id(older).is_err(), "just-phashed provisional deleted");
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { .. }
        ));
    }

    #[test]
    fn exact_never_deletes_or_flags_matched_other_row() {
        // Just-phashed is organized → no action; other (provisional) untouched.
        let db = open_memory_db();
        let provisional = db
            .insert_file(&on_disk("other-prov.mp4"), 1, Some("bbbbbbbbbbbbbbbb".into()))
            .expect("prov");
        let just = db
            .insert_file(&on_disk("just-org.mp4"), 2, None)
            .expect("just");
        db.mark_file_organized(just).expect("org");
        let out = write_phashes(
            &db,
            &[(just, Some("bbbbbbbbbbbbbbbb".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(provisional).is_ok());
        assert!(db.get_file_by_id(just).is_ok());
        assert!(db.get_pending_suspected_duplicate(provisional).unwrap().is_none());
        assert!(db.get_pending_suspected_duplicate(just).unwrap().is_none());
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
    }

    #[test]
    fn exact_organized_just_phashed_takes_no_action() {
        let db = open_memory_db();
        let a = db
            .insert_file(&on_disk("both-a.mp4"), 1, Some("cccccccccccccccc".into()))
            .expect("a");
        let b = db
            .insert_file(&on_disk("both-b.mp4"), 2, None)
            .expect("b");
        db.mark_file_organized(b).expect("org");
        // b already hashed? No — first write. But organized → no delete/flag.
        let out = write_phashes(
            &db,
            &[(b, Some("cccccccccccccccc".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(a).is_ok());
        assert!(db.get_file_by_id(b).is_ok());
        assert!(db.get_pending_suspected_duplicate(a).unwrap().is_none());
        assert!(db.get_pending_suspected_duplicate(b).unwrap().is_none());
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
    }

    #[test]
    fn exact_deletes_self_even_when_other_pipeline_is_running() {
        // Other running must not protect a provisional just-phashed self from delete,
        // and must never make us flag/delete the other.
        let db = open_memory_db();
        let older = db
            .insert_file(
                &on_disk("busy-older.mp4"),
                1,
                Some("dddddddddddddddd".into()),
            )
            .expect("older");
        let older_status_before = db.get_file_by_id(older).unwrap().status;
        db.insert_job(&crate::database::NewJobRow {
            status: "running",
            job_type: "pipeline",
            payload: &format!("{{\"file_id\":{older}}}"),
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("job");
        let newer = db
            .insert_file("/tmp/busy-newer.mp4", 2, None)
            .expect("newer");
        assert!(db.has_running_pipeline_job(older).unwrap());
        assert!(db.may_auto_act_on_self(newer).unwrap());
        let out = write_phashes(
            &db,
            &[(newer, Some("dddddddddddddddd".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(newer).is_err());
        assert!(db.get_file_by_id(older).is_ok());
        assert_eq!(
            db.get_file_by_id(older).unwrap().status,
            older_status_before,
            "matched other never auto-flagged"
        );
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { .. }
        ));
    }

    #[test]
    fn near_flags_just_phashed_not_organized_other() {
        let db = open_memory_db();
        let older = db
            .insert_file(&on_disk("near-org-older.mp4"), 1, None)
            .expect("older");
        let newer = db
            .insert_file(
                &on_disk("near-org-newer.mp4"),
                2,
                Some("0000000000000000".into()),
            )
            .expect("newer");
        db.update_metadata(&crate::database::Metadata {
            file_id: newer,
            title: Some("lib".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        db.mark_file_organized(newer).expect("org");
        write_phashes(
            &db,
            &[(older, Some("000000000000000f".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(
            db.get_file_by_id(older).unwrap().status,
            file_status::suspected_duplicate
        );
        assert_ne!(
            db.get_file_by_id(newer).unwrap().status,
            file_status::suspected_duplicate
        );
        let sus = db
            .get_pending_suspected_duplicate(older)
            .unwrap()
            .expect("pending");
        assert_eq!(sus.keeper_id, newer);
    }

    #[test]
    fn running_pipeline_job_matches_exact_file_id_not_prefix() {
        let db = open_memory_db();
        let id1 = db.insert_file("/tmp/id1.mp4", 1, None).expect("1");
        assert_eq!(id1, 1);
        db.insert_job(&crate::database::NewJobRow {
            status: "running",
            job_type: "pipeline",
            payload: "{\"file_id\":12}",
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("job");
        assert!(
            !db.has_running_pipeline_job(1).unwrap(),
            "file_id 1 must not match payload file_id 12"
        );
        assert!(db.has_running_pipeline_job(12).unwrap());
    }

    #[test]
    fn queued_pipeline_does_not_block_auto_act_on_self() {
        // B1: watcher enqueues pipeline before phash; queued must not count as busy.
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("keeper-q.mp4"),
                1,
                Some("ffffffffffffffff".into()),
            )
            .expect("keeper");
        db.mark_file_organized(keeper).expect("org");
        let newer = db
            .insert_file("/tmp/new-dup-q.mp4", 2, None)
            .expect("newer");
        db.insert_job(&crate::database::NewJobRow {
            status: "queued",
            job_type: "pipeline",
            payload: &format!("{{\"file_id\":{newer}}}"),
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("job");
        assert!(!db.has_running_pipeline_job(newer).unwrap());
        assert!(db.may_auto_act_on_self(newer).unwrap());
        let out = write_phashes(
            &db,
            &[(newer, Some("ffffffffffffffff".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(newer).is_err());
        assert!(db.get_file_by_id(keeper).is_ok());
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { .. }
        ));
    }

    #[test]
    fn running_self_skips_auto_action() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("run-keeper.mp4"),
                1,
                Some("0123456789abcdef".into()),
            )
            .expect("k");
        let self_id = db
            .insert_file("/tmp/run-self.mp4", 2, None)
            .expect("self");
        db.insert_job(&crate::database::NewJobRow {
            status: "running",
            job_type: "pipeline",
            payload: &format!("{{\"file_id\":{self_id}}}"),
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("job");
        assert!(!db.may_auto_act_on_self(self_id).unwrap());
        let out = write_phashes(
            &db,
            &[(self_id, Some("0123456789abcdef".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(self_id).is_ok());
        assert!(db.get_file_by_id(keeper).is_ok());
        assert!(db.get_pending_suspected_duplicate(self_id).unwrap().is_none());
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
    }

    #[test]
    fn organized_at_survives_succeeded_job_prune() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("prune-keeper.mp4"),
                1,
                Some("fedcba9876543210".into()),
            )
            .expect("k");
        db.mark_file_organized(keeper).expect("org");
        db.insert_job(&crate::database::NewJobRow {
            status: "succeeded",
            job_type: "pipeline",
            payload: &format!("{{\"file_id\":{keeper}}}"),
            attempts: 1,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("job");
        // Flood terminal jobs then prune past the keeper's succeeded row
        for i in 0..5 {
            db.insert_job(&crate::database::NewJobRow {
                status: "succeeded",
                job_type: "pipeline",
                payload: &format!("{{\"file_id\":999{i}}}"),
                attempts: 1,
                max_attempts: 3,
                error: None,
                retryable: true,
            })
            .expect("flood");
        }
        let removed = db.prune_terminal_jobs(2).expect("prune");
        assert!(removed >= 1);
        assert!(
            db.is_organized_file(keeper).unwrap(),
            "organized_at must survive Jobs prune"
        );
        let dup = db
            .insert_file("/tmp/prune-dup.mp4", 2, None)
            .expect("dup");
        let out = write_phashes(
            &db,
            &[(dup, Some("fedcba9876543210".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(keeper).is_ok(), "organized keeper not auto-deleted");
        assert!(db.get_file_by_id(dup).is_err());
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { .. }
        ));
    }

    #[test]
    fn rescan_existing_phash_does_not_auto_act() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("rescan-k.mp4"),
                1,
                Some("0000000000000000".into()),
            )
            .expect("k");
        db.mark_file_organized(keeper).expect("org");
        let self_id = db
            .insert_file(
                "/tmp/rescan-self.mp4",
                2,
                Some("0000000000000000".into()),
            )
            .expect("self");
        // Already hashed → rescan must not delete
        let out = write_phashes(
            &db,
            &[(self_id, Some("0000000000000000".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(self_id).is_ok());
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
    }

    #[test]
    fn invalid_job_payload_does_not_break_running_lookup() {
        let db = open_memory_db();
        let id = db.insert_file("/tmp/bad-payload.mp4", 1, None).expect("f");
        db.insert_job(&crate::database::NewJobRow {
            status: "running",
            job_type: "pipeline",
            payload: "not-json{{{",
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("bad");
        db.insert_job(&crate::database::NewJobRow {
            status: "running",
            job_type: "pipeline",
            payload: &format!("{{\"file_id\":{id}}}"),
            attempts: 0,
            max_attempts: 3,
            error: None,
            retryable: true,
        })
        .expect("good");
        assert!(db.has_running_pipeline_job(id).unwrap());
    }

    #[test]
    fn phash_tombstone_skips_keeper_id() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                "/tmp/ts-keeper.mp4",
                1,
                Some("9999999999999999".into()),
            )
            .expect("k");
        db.insert_duplicate_tombstone(
            "/tmp/ts-path.mp4",
            1,
            Some("9999999999999999"),
            Some(keeper),
        )
        .expect("ts");
        let out = write_phashes(
            &db,
            &[(keeper, Some("9999999999999999".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(keeper).is_ok());
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
    }

    #[test]
    fn just_phashed_provisional_deleted_matched_other_untouched() {
        // THE RULE: act only on just-phashed self — even when self is older/smaller.
        let db = open_memory_db();
        let older = db
            .insert_file(&on_disk("surv-older.mp4"), 1, None)
            .expect("older");
        db.update_file_status(older, file_status::processing)
            .expect("processing");
        let newer = db
            .insert_file(
                &on_disk("surv-newer.mp4"),
                2,
                Some("eeeeeeeeeeeeeeee".into()),
            )
            .expect("newer");
        let out = write_phashes(
            &db,
            &[(older, Some("eeeeeeeeeeeeeeee".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(db.get_file_by_id(older).is_err(), "just-phashed self deleted");
        assert!(db.get_file_by_id(newer).is_ok(), "matched other never deleted");
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::SkippedDuplicate { .. }
        ));
    }

    #[test]
    fn path_tombstone_blocks_same_size_clears_different_size() {
        let db = open_memory_db();
        db.insert_duplicate_tombstone("/tmp/ts.mp4", 100, Some("deadbeefdeadbeef"), None)
            .expect("ts");
        assert_eq!(
            db.check_path_tombstone("/tmp/ts.mp4", 100).unwrap(),
            crate::database::PathTombstoneAction::Block
        );
        assert_eq!(
            db.check_path_tombstone("/tmp/ts.mp4", 200).unwrap(),
            crate::database::PathTombstoneAction::Cleared
        );
        assert_eq!(
            db.check_path_tombstone("/tmp/ts.mp4", 200).unwrap(),
            crate::database::PathTombstoneAction::None
        );
    }

    #[test]
    fn phash_tombstone_skips_organized_file_with_metadata() {
        let db = open_memory_db();
        db.insert_duplicate_tombstone("/tmp/old.mp4", 1, Some("1111111111111111"), Some(9))
            .expect("ts");
        let organized = db
            .insert_file(
                "/tmp/organized.mp4",
                2,
                Some("1111111111111111".into()),
            )
            .expect("file");
        db.update_metadata(&crate::database::Metadata {
            file_id: organized,
            title: Some("kept".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        let out = write_phashes(
            &db,
            &[(organized, Some("1111111111111111".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(out[0].1, PhashApplyOutcome::Written);
        assert!(db.get_file_by_id(organized).is_ok());
    }

    #[test]
    fn phash_tombstone_removes_provisional_without_metadata() {
        let db = open_memory_db();
        db.insert_duplicate_tombstone("/tmp/old2.mp4", 1, Some("2222222222222222"), Some(99))
            .expect("ts");
        let provisional = db
            .insert_file(
                "/tmp/prov.mp4",
                2,
                None,
            )
            .expect("file");
        assert_ne!(provisional, 99);
        let out = write_phashes(
            &db,
            &[(provisional, Some("2222222222222222".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert!(matches!(
            out[0].1,
            PhashApplyOutcome::Tombstoned {
                keeper_id: Some(99),
                ..
            }
        ));
        assert!(db.get_file_by_id(provisional).is_err());
    }

    #[test]
    fn path_tombstone_blocks_rescan_after_confirm_even_when_suppress_expired() {
        let db = open_memory_db();
        let path = "/tmp/confirm-rescan.mp4";
        let keeper = db
            .insert_file("/tmp/confirm-keeper.mp4", 1, Some("0000000000000000".into()))
            .expect("k");
        let near = db
            .insert_file(path, 1, Some("000000000000000f".into()))
            .expect("n");
        db.mark_suspected_duplicate_atomic(near, keeper, 4)
            .expect("mark");
        db.confirm_suspected_duplicate(near).expect("confirm");
        assert!(db.get_file_by_id(near).is_err());
        let supp = PathSuppression::new(std::time::Duration::from_millis(30));
        supp.suppress(std::path::Path::new(path));
        supp.advance_clock(std::time::Duration::from_millis(60));
        assert!(!supp.is_suppressed(std::path::Path::new(path)));
        let scanned = vec![ScannedFile {
            path: PathBuf::from(path),
            size: 1,
            mtime: None,
        }];
        let (imported, _) =
            import_files_pending_phash(&db, &scanned, Some(&supp), true)
                .expect("import");
        assert!(imported.is_empty(), "path tombstone must block re-ingest");
    }

    #[test]
    fn ignore_survives_rescan_import_and_write_phashes() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                &on_disk("ignore-keeper.mp4"),
                1,
                Some("0000000000000000".into()),
            )
            .expect("keeper");
        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/ignore-near.mp4"),
            size: 2,
            mtime: None,
        }];
        let (imported, _) = import_files_pending_phash(&db,
            &scanned,
            None,
            true)
        .expect("import");
        let near_id = imported[0].file_id;
        let results = [(near_id, Some("000000000000000f".into()))];
        write_phashes(&db, &results, None, test_near_phash_max_distance).expect("hash");
        assert_eq!(
            db.get_file_by_id(near_id).unwrap().status,
            file_status::suspected_duplicate
        );
        db.resolve_suspected_duplicate(near_id, "ignored")
            .expect("ignore");
        assert_eq!(db.get_file_by_id(near_id).unwrap().status, file_status::ready);

        let (again, jobs) = import_files_pending_phash(&db,
            &scanned,
            None,
            true)
        .expect("rescan import");
        assert_eq!(again[0].file_id, near_id);
        assert!(jobs.is_empty());
        assert_eq!(db.get_file_by_id(near_id).unwrap().status, file_status::ready);
        let row = db
            .get_suspected_duplicate_row(near_id)
            .expect("row")
            .expect("exists");
        assert_eq!(row.resolution, "ignored");
        assert_eq!(row.keeper_id, keeper);

        let outcomes = write_phashes(
            &db,
            &[(near_id, Some("000000000000000f".into()))],
            None,
            test_near_phash_max_distance,
        )
        .expect("write");
        assert_eq!(outcomes[0].1, PhashApplyOutcome::Written);
        assert_eq!(db.get_file_by_id(near_id).unwrap().status, file_status::ready);
        assert_eq!(
            db.get_suspected_duplicate_row(near_id)
                .unwrap()
                .unwrap()
                .resolution,
            "ignored"
        );
    }

    #[test]
    fn rescan_keeper_does_not_reverse_flag() {
        let db = open_memory_db();
        let keeper = db
            .insert_file(
                "/tmp/rev-keeper.mp4",
                1,
                Some("0000000000000000".into()),
            )
            .expect("keeper");
        let near = db
            .insert_file(
                "/tmp/rev-near.mp4",
                2,
                Some("000000000000000f".into()),
            )
            .expect("near");
        db.mark_suspected_duplicate_atomic(near, keeper, 4)
            .expect("mark");
        assert_eq!(
            db.get_file_by_id(near).unwrap().status,
            file_status::suspected_duplicate
        );

        let scanned = vec![ScannedFile {
            path: PathBuf::from("/tmp/rev-keeper.mp4"),
            size: 1,
            mtime: None,
        }];
        let (imported, jobs) = import_files_pending_phash(&db,
            &scanned,
            None,
            true)
        .expect("rescan keeper");
        assert_eq!(imported[0].file_id, keeper);
        assert!(jobs.is_empty());
        assert_eq!(db.get_file_by_id(keeper).unwrap().status, file_status::ready);
        assert!(db
            .get_pending_suspected_duplicate(keeper)
            .unwrap()
            .is_none());
    }

    #[test]
    fn fill_media_info_failed_probe_stamps_and_does_not_retry() {
        let dir = crate::test_dir().join(format!(
            "idam-media-fail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let junk = dir.join("not-a-video.mp4");
        fs::write(&junk, b"this is not a media container").expect("write");
        let mtime = crate::ffmpeg::file_mtime_unix(&junk);

        let db = Arc::new(Mutex::new(open_memory_db()));
        let file_id = {
            let guard = db.lock().expect("lock");
            guard
                .upsert_file_with_mtime(
                    junk.to_str().expect("utf8"),
                    32,
                    None,
                    mtime,
                )
                .expect("upsert")
                .0
        };
        let imported = vec![ImportedFile {
            file_id,
            is_new: true,
        }];

        let filled = fill_media_info_for_imported(&db, &imported).expect("fill");
        assert_eq!(filled, 0, "failed probe must not count as media fill");
        {
            let guard = db.lock().expect("lock");
            let row = guard.get_file_by_id(file_id).expect("row");
            assert!(
                row.media_probed_mtime.is_some(),
                "failed probe must stamp media_probed_mtime"
            );
            assert!(!Database::record_needs_media_info(&row));
            assert!(
                media_info_jobs_for_imported(&guard, &imported).is_empty(),
                "second pass must not re-queue"
            );
            let logs = guard.list_error_logs(10).expect("logs");
            assert!(
                logs.iter().any(|e| e.category == "ffprobe"),
                "bad file should write ErrorLog"
            );
        }
        let filled_again = fill_media_info_for_imported(&db, &imported).expect("refill");
        assert_eq!(filled_again, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_ffprobe_does_not_stamp_and_logs_once() {
        let dir = crate::test_dir().join(format!(
            "idam-media-unavail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let a = dir.join("a.mp4");
        let b = dir.join("b.mp4");
        fs::write(&a, b"x").expect("a");
        fs::write(&b, b"y").expect("b");
        let db = open_memory_db();
        let id_a = db
            .upsert_file_with_mtime(a.to_str().unwrap(), 1, None, Some(11))
            .expect("a")
            .0;
        let id_b = db
            .upsert_file_with_mtime(b.to_str().unwrap(), 1, None, Some(22))
            .expect("b")
            .0;
        let jobs = vec![
            MediaInfoJob {
                file_id: id_a,
                path: a.clone(),
            },
            MediaInfoJob {
                file_id: id_b,
                path: b.clone(),
            },
        ];
        let (results, cancelled) =
            compute_media_info_jobs_with_probe_gate(&jobs, |_| {}, false, || false);
        assert!(!cancelled);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| !r.should_stamp));
        let filled = write_media_info(&db, &results).expect("write");
        assert_eq!(filled, 0);
        let row_a = db.get_file_by_id(id_a).expect("a");
        let row_b = db.get_file_by_id(id_b).expect("b");
        assert!(row_a.media_probed_mtime.is_none());
        assert!(row_b.media_probed_mtime.is_none());
        assert!(Database::record_needs_media_info(&row_a));
        assert!(Database::record_needs_media_info(&row_b));
        let logs = db.list_error_logs(20).expect("logs");
        let ffprobe_logs: Vec<_> = logs.iter().filter(|e| e.category == "ffprobe").collect();
        assert_eq!(
            ffprobe_logs.len(),
            1,
            "tool missing must write exactly one ErrorLog, got {ffprobe_logs:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_timeout_probe_is_not_unavailable_and_stamps() {
        if !crate::ffmpeg::check_ffmpeg_available() || !crate::ffmpeg::check_ffprobe_available() {
            eprintln!("skip: ffmpeg/ffprobe unavailable");
            return;
        }
        let dir = crate::test_dir().join(format!(
            "idam-media-timeout-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let clip = make_test_clip(&dir);
        if !clip.is_file() {
            eprintln!("skip: could not build test clip");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let mtime = crate::ffmpeg::file_mtime_unix(&clip).expect("mtime");
        let err = crate::ffmpeg::probe_media_info_with_timeout(
            &clip,
            std::time::Duration::from_secs(0),
        )
        .expect_err("zero timeout must fail");
        assert!(
            err.is_timed_out(),
            "expected TimedOut, got {err:?}"
        );
        assert!(
            !err.is_tool_unavailable(),
            "timeout must not be classified as tool unavailable: {err}"
        );

        let db = open_memory_db();
        let id = db
            .upsert_file_with_mtime(clip.to_str().unwrap(), 100, None, Some(mtime))
            .expect("upsert")
            .0;
        let results = vec![MediaProbeResult {
            file_id: id,
            path: clip.clone(),
            info: MediaInfo::default(),
            mtime: Some(mtime),
            filled: false,
            error: Some(err.to_string()),
            should_stamp: !err.is_tool_unavailable(),
            tool_unavailable: err.is_tool_unavailable(),
        }];
        assert!(results[0].should_stamp);
        assert!(!results[0].tool_unavailable);
        let filled = write_media_info(&db, &results).expect("write");
        assert_eq!(filled, 0);
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.media_probed_mtime, Some(mtime));
        assert!(!Database::record_needs_media_info(&row));
        let logs = db.list_error_logs(5).expect("logs");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].category, "ffprobe");
        assert!(
            !logs[0].message.contains("unavailable"),
            "timeout must not log batch-unavailable: {:?}",
            logs[0].message
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_ffprobe_binary_is_unavailable_and_does_not_stamp() {
        let err = crate::ffmpeg::run_command_with_timeout_for_test(
            "idam-ffprobe-bin-that-does-not-exist",
            &[],
            std::time::Duration::from_secs(1),
        )
        .expect_err("missing binary");
        let probe_err = crate::ffmpeg::ProbeError::from(err);
        assert!(
            probe_err.is_tool_unavailable(),
            "spawn NotFound must be tool unavailable: {probe_err}"
        );
        assert!(!probe_err.is_timed_out());

        let db = open_memory_db();
        let id = db
            .upsert_file_with_mtime("/tmp/missing-bin.mp4", 1, None, Some(42))
            .expect("id")
            .0;
        let results = vec![MediaProbeResult {
            file_id: id,
            path: PathBuf::from("/tmp/missing-bin.mp4"),
            info: MediaInfo::default(),
            mtime: Some(42),
            filled: false,
            error: Some(probe_err.to_string()),
            should_stamp: !probe_err.is_tool_unavailable(),
            tool_unavailable: probe_err.is_tool_unavailable(),
        }];
        assert!(!results[0].should_stamp);
        assert!(results[0].tool_unavailable);
        let filled = write_media_info(&db, &results).expect("write");
        assert_eq!(filled, 0);
        let row = db.get_file_by_id(id).expect("row");
        assert!(row.media_probed_mtime.is_none());
        assert!(Database::record_needs_media_info(&row));
        let logs = db.list_error_logs(5).expect("logs");
        assert_eq!(logs.len(), 1);
        assert!(logs[0].message.contains("unavailable"));
    }

    #[test]
    fn backfill_media_info_skips_stamped_failures_and_continues() {
        let dir = crate::test_dir().join(format!(
            "idam-media-backfill-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let bad = dir.join("bad.mp4");
        fs::write(&bad, b"not media").expect("bad");
        let good_clip = make_test_clip(&dir);
        if !good_clip.is_file() {
            eprintln!("skip: ffmpeg unavailable for backfill media test");
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        let db = Arc::new(Mutex::new(open_memory_db()));
        let (bad_id, good_id) = {
            let guard = db.lock().expect("lock");
            let bad_mtime = crate::ffmpeg::file_mtime_unix(&bad);
            let bad_id = guard
                .upsert_file_with_mtime(bad.to_str().unwrap(), 9, None, bad_mtime)
                .expect("bad")
                .0;
            // Stamp failure so backfill must skip this id
            guard
                .update_file_media_info(
                    bad_id,
                    &FileMediaInfoUpdate {
                        mtime: bad_mtime,
                        media_probed_mtime: Some(bad_mtime.unwrap_or(0)),
                        ..FileMediaInfoUpdate::default()
                    },
                )
                .expect("stamp");
            let good_mtime = crate::ffmpeg::file_mtime_unix(&good_clip);
            let good_id = guard
                .upsert_file_with_mtime(
                    good_clip.to_str().unwrap(),
                    100,
                    None,
                    good_mtime,
                )
                .expect("good")
                .0;
            (bad_id, good_id)
        };

        let cancel = AtomicBool::new(false);
        let result =
            backfill_media_info_with_progress(&db, 10, &cancel, |_| {}).expect("backfill");
        assert!(!result.cancelled);
        assert!(
            result.filled >= 1,
            "backfill must probe past stamped failure and fill good file"
        );
        let guard = db.lock().expect("lock");
        let bad_row = guard.get_file_by_id(bad_id).expect("bad");
        let good_row = guard.get_file_by_id(good_id).expect("good");
        assert!(!Database::record_needs_media_info(&bad_row));
        assert!(
            good_row.media_probed_mtime.is_some(),
            "good file must be stamped"
        );
        assert!(
            good_row.duration.is_some() || good_row.video_codec.is_some(),
            "good file should gain media fields"
        );
        let needing = guard.list_files_needing_media_info(10).expect("need");
        assert!(needing.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_media_info_success_writes_none_sentinel_for_absent_streams() {
        let db = open_memory_db();
        let id = db
            .upsert_file_with_mtime("/audio-only.mp3", 10, None, Some(50))
            .expect("upsert")
            .0;
        let results = vec![MediaProbeResult {
            file_id: id,
            path: PathBuf::from("/audio-only.mp3"),
            info: MediaInfo {
                duration: Some(3.5),
                audio_codec: Some("aac".into()),
                ..MediaInfo::default()
            },
            mtime: Some(50),
            filled: true,
            error: None,
            should_stamp: true,
            tool_unavailable: false,
        }];
        let filled = write_media_info(&db, &results).expect("write");
        assert_eq!(filled, 1);
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.audio_codec.as_deref(), Some("aac"));
        assert_eq!(
            row.video_codec.as_deref(),
            Some(crate::database::codec_bucket_none)
        );
        let dist = db.query_codec_distribution().expect("dist");
        assert!(dist
            .video_codecs
            .iter()
            .any(|c| c.name == crate::database::codec_bucket_none && c.count == 1));
    }

    #[test]
    fn write_media_info_failure_leaves_codecs_null_as_probe_failed_bucket() {
        let db = open_memory_db();
        let id = db
            .upsert_file_with_mtime("/bad.mp4", 10, None, Some(77))
            .expect("upsert")
            .0;
        let results = vec![MediaProbeResult {
            file_id: id,
            path: PathBuf::from("/bad.mp4"),
            info: MediaInfo::default(),
            mtime: Some(77),
            filled: false,
            error: Some("ffprobe failed: boom".into()),
            should_stamp: true,
            tool_unavailable: false,
        }];
        let filled = write_media_info(&db, &results).expect("write");
        assert_eq!(filled, 0);
        let row = db.get_file_by_id(id).expect("row");
        assert!(row.video_codec.is_none());
        assert!(row.audio_codec.is_none());
        assert_eq!(row.media_probed_mtime, Some(77));
        let dist = db.query_codec_distribution().expect("dist");
        assert!(dist.video_codecs.iter().any(|c| {
            c.name == crate::database::codec_bucket_probe_failed && c.count == 1
        }));
    }

    #[test]
    fn compute_media_info_jobs_respects_cancel_flag_and_emits_cancelled_phase() {
        let dir = crate::test_dir().join(format!(
            "idam-media-cancel-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let a = dir.join("a.mp4");
        let b = dir.join("b.mp4");
        fs::write(&a, b"x").expect("a");
        fs::write(&b, b"y").expect("b");
        let jobs = vec![
            MediaInfoJob {
                file_id: 1,
                path: a,
            },
            MediaInfoJob {
                file_id: 2,
                path: b,
            },
        ];
        let cancel_after_first = std::sync::atomic::AtomicBool::new(false);
        let phases = std::sync::Mutex::new(Vec::<String>::new());
        let (results, cancelled) = compute_media_info_jobs_with_probe_gate(
            &jobs,
            |ev| {
                phases.lock().expect("phases").push(ev.phase.clone());
                if ev.phase == "batch" {
                    cancel_after_first.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
            false,
            || cancel_after_first.load(std::sync::atomic::Ordering::SeqCst),
        );
        assert!(cancelled);
        assert_eq!(results.len(), 1, "second job must be skipped after cancel");
        let phases = phases.lock().expect("phases");
        assert_eq!(phases.first().map(String::as_str), Some("started"));
        assert_eq!(phases.last().map(String::as_str), Some("cancelled"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backfill_media_info_cancel_stops_midway_and_persists_partial() {
        if !crate::ffmpeg::check_ffprobe_available() {
            eprintln!("skip: ffprobe unavailable for cancel backfill test");
            return;
        }
        let dir = crate::test_dir().join(format!(
            "idam-media-backfill-cancel-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("dir");
        let clip = make_test_clip(&dir);
        if !clip.is_file() {
            eprintln!("skip: ffmpeg unavailable for cancel backfill test");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let second = dir.join("second.mp4");
        fs::copy(&clip, &second).expect("copy");
        let db = Arc::new(Mutex::new(open_memory_db()));
        {
            let guard = db.lock().expect("lock");
            let m1 = crate::ffmpeg::file_mtime_unix(&clip);
            let m2 = crate::ffmpeg::file_mtime_unix(&second);
            let _ = guard
                .upsert_file_with_mtime(clip.to_str().unwrap(), 100, None, m1)
                .expect("c1");
            let _ = guard
                .upsert_file_with_mtime(second.to_str().unwrap(), 100, None, m2)
                .expect("c2");
        }
        let cancel = AtomicBool::new(false);
        let result = backfill_media_info_with_progress(&db, 10, &cancel, |ev| {
            if ev.phase == "batch" && ev.completed >= 1 {
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .expect("backfill");
        assert!(result.cancelled, "backfill must report cancelled");
        assert!(
            result.processed >= 1 && result.processed < 2,
            "partial progress expected, got processed={}",
            result.processed
        );
        let guard = db.lock().expect("lock");
        let needing = guard.list_files_needing_media_info(10).expect("need");
        assert_eq!(
            needing.len(),
            1,
            "one file should remain needing media info after cancel"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Trash of a NAS or of Linux, copies a NAS makes itself, and side files of macOS
    #[test]
    fn nas_trash_and_side_files_are_not_videos() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["#recycle", "@Recycle", ".Trash-1000/files", "@eaDir/a.mp4", "Trash-1"] {
            let folder = dir.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("a.mp4"), b"a").unwrap();
            let kept = folder.ends_with("Trash-1");
            assert_eq!(is_video_path(&folder.join("a.mp4")), kept, "{folder:?}");
        }
        fs::write(dir.path().join("._b.mp4"), b"side").unwrap();
        fs::write(dir.path().join("_.b.mp4"), b"real").unwrap();
        let mut found: Vec<_> = walk(dir.path(), &ScanWalkOptions::default())
            .files
            .iter()
            .map(|f| f.path.strip_prefix(dir.path()).unwrap().to_path_buf())
            .collect();
        found.sort();
        assert_eq!(found, [Path::new("Trash-1").join("a.mp4"), PathBuf::from("_.b.mp4")]);
    }

    const HASH: &str = "abcdabcdabcdabcd";
    const NEAR_HASH: &str = "abcdabcdabcdabce";

    /// A file on disk with its row
    fn add(db: &Database, path: &Path, content: &[u8], phash: Option<&str>) -> i64 {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        db.insert_file(path.to_str().unwrap(), content.len() as u64, phash.map(String::from))
            .unwrap()
    }

    fn hashed(db: &Database, id: i64, phash: &str) -> PhashApplyOutcome {
        let results = [(id, Some(phash.to_string()))];
        write_phashes(db, &results, None, test_near_phash_max_distance).unwrap()[0].1.clone()
    }

    #[test]
    fn a_file_is_no_duplicate_of_files_that_are_gone() {
        for hash in [HASH, NEAR_HASH] {
            let dir = tempfile::tempdir().unwrap();
            let db = open_memory_db();
            let gone: Vec<i64> = ["clip.mkv", "older.avi"]
                .iter()
                .map(|name| {
                    let id = add(&db, &dir.path().join(name), name.as_bytes(), Some(HASH));
                    fs::remove_file(dir.path().join(name)).unwrap();
                    id
                })
                .collect();
            let new = add(&db, &dir.path().join("clip.mp4"), b"remuxed", None);
            assert_eq!(hashed(&db, new, hash), PhashApplyOutcome::Written);
            assert_eq!(db.get_file_by_id(new).unwrap().status, file_status::ready);
            for id in gone {
                assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::missing);
            }
            // One that is there still counts
            let there = add(&db, &dir.path().join("there.mp4"), b"another one", None);
            assert_ne!(hashed(&db, there, HASH), PhashApplyOutcome::Written);
        }
    }

    #[test]
    fn a_file_we_are_moving_still_counts_as_there() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_memory_db();
        let moving = dir.path().join("moving.mp4");
        let keeper = add(&db, &moving, b"moving", Some(HASH));
        fs::remove_file(&moving).unwrap();
        db.set_pending_move_to(keeper, "/library/moving.mp4", None).unwrap();
        let copy = add(&db, &dir.path().join("copy.mp4"), b"a copy", None);
        assert!(matches!(hashed(&db, copy, HASH), PhashApplyOutcome::SkippedDuplicate { .. }));
        assert_eq!(db.get_file_by_id(keeper).unwrap().status, file_status::ready);
    }

    #[test]
    fn a_rated_or_played_file_is_never_removed_as_a_duplicate() {
        let marks: [fn(&Database, i64); 2] = [
            |db, id| db.set_file_rating(id, Some(5)).unwrap(),
            |db, id| db.record_file_play(id).map(|_| ()).unwrap(),
        ];
        for mark in marks {
            let dir = tempfile::tempdir().unwrap();
            let db = open_memory_db();
            add(&db, &dir.path().join("keeper.mp4"), b"keeper", Some(HASH));
            let marked = add(&db, &dir.path().join("marked.mp4"), b"marked", None);
            mark(&db, marked);
            assert_eq!(hashed(&db, marked, HASH), PhashApplyOutcome::Written);
            assert!(db.get_file_by_id(marked).is_ok());

            // The same for a hash the user confirmed as a duplicate before
            let other = "1111222233334444";
            db.insert_duplicate_tombstone("/gone.mp4", 9, Some(other), None).unwrap();
            let marked = add(&db, &dir.path().join("marked-2.mp4"), b"marked 2", None);
            mark(&db, marked);
            assert_eq!(hashed(&db, marked, other), PhashApplyOutcome::Written);
            assert!(db.get_file_by_id(marked).is_ok());
        }
    }

    /// Needs ffprobe or a stand-in that fails for files that are not there
    #[test]
    fn a_file_out_of_reach_is_probed_again_later() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Mutex::new(open_memory_db()));
        let away = dir.path().join("away.mp4");
        let id = {
            let guard = db.lock().unwrap();
            let path = away.to_str().unwrap();
            guard.upsert_file_with_mtime(path, 1, None, Some(42)).unwrap().0
        };
        let jobs = [MediaInfoJob { file_id: id, path: away.clone() }];
        let (results, _) = compute_media_info_jobs_with_probe_gate(&jobs, |_| {}, true, || false);
        assert!(!results[0].should_stamp, "{results:?}");
        write_media_info(&db.lock().unwrap(), &results).unwrap();
        assert!(db.lock().unwrap().file_needs_media_info(id).unwrap());

        // The backfill does not spend its limit on it, and says so once
        let there = dir.path().join("there.mp4");
        fs::write(&there, b"x").unwrap();
        let path = there.to_str().unwrap();
        db.lock().unwrap().upsert_file_with_mtime(path, 1, None, Some(42)).unwrap();
        let run = || {
            let cancel = AtomicBool::new(false);
            backfill_media_info_with_progress(&db, 1, &cancel, |_| {}).unwrap().processed
        };
        assert_eq!(run(), 1);
        let logs = db.lock().unwrap().list_error_logs(20).unwrap();
        assert!(logs.iter().any(|log| log.message.contains("not reachable")), "{logs:?}");
        assert!(logs.iter().all(|log| log.file_id != Some(id)), "{logs:?}");

        // Stamped without any result by an earlier version, while the drive was away
        let nothing = FileMediaInfoUpdate {
            mtime: Some(42),
            media_probed_mtime: Some(42),
            ..FileMediaInfoUpdate::default()
        };
        db.lock().unwrap().update_file_media_info(id, &nothing).unwrap();
        fs::write(&away, b"x").unwrap();
        fs::remove_file(&there).unwrap();
        assert_eq!(run(), 1);
    }

    /// Its drive is unplugged, or the user deleted the folder of this one video
    #[test]
    fn a_match_on_an_unplugged_drive_is_shown_as_a_duplicate() {
        for (hash, distance) in [(HASH, 0), (NEAR_HASH, 2)] {
            let dir = tempfile::tempdir().unwrap();
            let (drive, away) = (dir.path().join("DriveA"), dir.path().join("unplugged"));
            let db = open_memory_db();
            db.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();
            let id = add(&db, &drive.join("lib/ABC/ABC.mkv"), b"library", Some(HASH));
            fs::rename(&drive, &away).unwrap();
            let new = add(&db, &dir.path().join("new.mp4"), b"another encode", None);
            let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance };
            assert_eq!(hashed(&db, new, hash), suspected);
            assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::ready);

            fs::rename(&away, &drive).unwrap();
            fs::remove_dir_all(drive.join("lib/ABC")).unwrap();
            let newer = add(&db, &dir.path().join("newer.mp4"), b"yet another", None);
            db.delete_file_record(new).unwrap();
            assert_eq!(hashed(&db, newer, hash), PhashApplyOutcome::Written);
            assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::missing);
        }
    }

    /// The library disk is away, and another one has its letter or name
    #[test]
    fn a_match_counts_when_a_second_disk_has_the_name_of_its_drive() {
        use crate::missing_reconcile::tests::volumes_dir;
        for (after_scan, watched) in [(false, false), (true, false), (false, true), (true, true)] {
            for (hash, distance) in [(HASH, 0), (NEAR_HASH, 2)] {
                let dir = tempfile::tempdir().unwrap();
                let disk = dir.path().join(volumes_dir).join("Untitled");
                let db = open_memory_db();
                if watched {
                    db.remember_watched(disk.join("Videos").to_str().unwrap(), 0, "folder").unwrap();
                }
                let id = add(&db, &disk.join("Videos/ABC/ABC.mkv"), b"library", Some(HASH));
                fs::rename(&disk, dir.path().join("first disk")).unwrap();
                fs::create_dir_all(&disk).unwrap();
                if after_scan {
                    db.update_file_status(id, file_status::missing).unwrap();
                }
                let new = add(&db, &disk.join("new.mp4"), b"another encode", None);
                let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance };
                assert_eq!(hashed(&db, new, hash), suspected, "{after_scan} {watched}");
                let status = if after_scan { file_status::missing } else { file_status::ready };
                assert_eq!(db.get_file_by_id(id).unwrap().status, status);

                // Back again, but without the folder of this one video
                fs::remove_dir_all(&disk).unwrap();
                fs::rename(dir.path().join("first disk"), &disk).unwrap();
                fs::remove_dir_all(disk.join("Videos/ABC")).unwrap();
                db.delete_file_record(new).unwrap();
                let newer = add(&db, &disk.join("newer.mp4"), b"yet another", None);
                assert_eq!(hashed(&db, newer, hash), PhashApplyOutcome::Written);
            }
        }
    }

    /// It was copied to the computer, then the program closed and the drive was unplugged
    #[test]
    fn a_move_from_an_unplugged_drive_is_finished_after_its_file_was_found() {
        let dir = tempfile::tempdir().unwrap();
        let (drive, moved) = (dir.path().join("DriveA"), dir.path().join("moved.mkv"));
        let db = open_memory_db();
        db.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();
        let id = add(&db, &drive.join("a.mkv"), b"library", Some(HASH));
        let from = db.get_file_by_id(id).unwrap().path;
        let to = crate::path_template::normalize_db_path(moved.to_str().unwrap());
        db.set_pending_move_to(id, &to, None).unwrap();
        fs::remove_dir_all(&drive).unwrap();
        let found = add(&db, &moved, b"library", None);
        let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance: 0 };
        assert_ne!(hashed(&db, found, HASH), suspected);

        // The drive is back, and the program starts
        db.finish_recovered_move(id, &from, &to).unwrap();
        let file = db.get_file_by_id(id).unwrap();
        assert_eq!((file.path, file.status.as_str()), (to, file_status::ready));
        assert_eq!(db.count_files().unwrap(), 1);
    }

    #[test]
    fn an_interrupted_move_on_an_unplugged_drive_drops_nothing() {
        for after_scan in [false, true] {
            for (hash, distance) in [(HASH, 0), (NEAR_HASH, 2)] {
                let dir = tempfile::tempdir().unwrap();
                let drive = dir.path().join("DriveA");
                let db = open_memory_db();
                db.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();
                let id = add(&db, &drive.join("lib/a.mkv"), b"library", Some(HASH));
                let target = drive.join("lib/b.mkv");
                db.set_pending_move_to(id, target.to_str().unwrap(), None).unwrap();
                fs::rename(&drive, dir.path().join("unplugged")).unwrap();
                if after_scan {
                    db.update_file_status(id, file_status::missing).unwrap();
                }
                let new = add(&db, &dir.path().join("new.mp4"), b"another encode", None);
                let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance };
                assert_eq!(hashed(&db, new, hash), suspected, "{after_scan}");
            }
        }
    }

    /// The user confirmed another encode, or the original itself, as a duplicate before
    #[test]
    fn a_returning_original_is_listed_unless_the_user_confirmed_it() {
        for confirmed_original in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (drive, back) = (dir.path().join("DriveA"), dir.path().join("DriveB"));
            let db = open_memory_db();
            db.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();
            let id = add(&db, &drive.join("lib/a.mkv"), b"original", Some(HASH));
            fs::rename(&drive, &back).unwrap();
            let copy = add(&db, &dir.path().join("copy.mkv"), b"original", None);
            assert_eq!(hashed(&db, copy, HASH), PhashApplyOutcome::Written);
            let copy = db.get_file_by_id(id).unwrap().path;
            assert!(Path::new(&copy).exists(), "the copy took over");

            db.insert_duplicate_tombstone("/other/encode.mp4", 99, Some(HASH), Some(id)).unwrap();
            if confirmed_original {
                let original = drive.join("lib/a.mkv");
                db.insert_duplicate_tombstone(original.to_str().unwrap(), 8, Some(HASH), Some(id))
                    .unwrap();
            }
            let returned = add(&db, &back.join("lib/a.mkv"), b"original", None);
            let outcome = hashed(&db, returned, HASH);
            if confirmed_original {
                assert!(matches!(outcome, PhashApplyOutcome::SkippedDuplicate { .. }
                    | PhashApplyOutcome::Tombstoned { .. }), "{outcome:?}");
            } else {
                let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance: 0 };
                assert_eq!(outcome, suspected);
            }
        }
    }

    /// Confirmed was a backup whose folders have the same names, not the original
    #[test]
    fn a_confirmed_backup_does_not_hide_the_returning_original() {
        for recycled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let volumes = dir.path().join(crate::missing_reconcile::tests::volumes_dir);
            let at = |place: &str| volumes.join(place).join("lib/a.mkv");
            let (drive, away) = (volumes.join("DriveA"), dir.path().join("unplugged"));
            let db = open_memory_db();
            let id = add(&db, &at("DriveA"), b"original", Some(HASH));
            let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance: 0 };
            let confirm = |file: i64, place: &str| {
                let path = at(place);
                db.delete_file_record(file).unwrap();
                db.insert_duplicate_tombstone(path.to_str().unwrap(), 8, Some(HASH), None).unwrap();
            };
            let copy = |place: &str| add(&db, &at(place), b"original", None);

            fs::rename(&drive, &away).unwrap();
            assert_eq!(hashed(&db, copy("F"), HASH), PhashApplyOutcome::Written);
            if recycled {
                // The original is back and kept, its backup is recycled. Then the same again
                fs::rename(&away, &drive).unwrap();
                fs::remove_file(at("F")).unwrap();
                db.delete_file_record(id).unwrap();
                let id = add(&db, &at("DriveA"), b"original", Some(HASH));
                db.insert_duplicate_tombstone(at("F").to_str().unwrap(), 8, Some(HASH), Some(id))
                    .unwrap();
                fs::rename(&drive, &away).unwrap();
                let other = add(&db, &dir.path().join("copy.mkv"), b"original", None);
                assert_eq!(hashed(&db, other, HASH), PhashApplyOutcome::Written);
                fs::rename(&away, &drive).unwrap();
                let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance: 0 };
                assert_eq!(hashed(&db, copy("DriveA"), HASH), suspected);
            } else {
                let second = copy("G");
                assert_eq!(hashed(&db, second, HASH), suspected);
                confirm(second, "G");
                fs::rename(&away, &drive).unwrap();
                assert_eq!(hashed(&db, copy("DriveA"), HASH), suspected);
            }
        }
    }

    /// The last scan marked its files missing
    #[test]
    fn a_missing_file_counts_while_its_drive_is_unplugged() {
        #[cfg(windows)]
        let drive = {
            let used = |letter: &char| Path::new(&format!("{letter}:\\")).exists();
            format!("{}:", ('D'..='Z').find(|letter| !used(letter)).unwrap())
        };
        #[cfg(target_os = "macos")]
        let drive = "/Volumes/no such drive";
        #[cfg(target_os = "linux")]
        let drive = "/mnt/no such drive";
        let dir = tempfile::tempdir().unwrap();
        let db = open_memory_db();
        let insert = |path: &str, size| db.insert_file(path, size, Some(HASH.into())).unwrap();
        let deleted = insert(dir.path().join("deleted.mp4").to_str().unwrap(), 1);
        let unplugged = insert(&format!("{drive}/lib/a.mp4"), 2);
        for id in [deleted, unplugged] {
            db.update_file_status(id, file_status::missing).unwrap();
        }
        let new = add(&db, &dir.path().join("new.mp4"), b"another encode", None);
        let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: unplugged, distance: 0 };
        assert_eq!(hashed(&db, new, HASH), suspected);
    }

    #[test]
    fn looking_for_readable_files_can_be_cancelled_and_shows_progress() {
        let db = Arc::new(Mutex::new(open_memory_db()));
        let drive = tempfile::tempdir().unwrap().path().join("gone");
        {
            let guard = db.lock().unwrap();
            guard.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();
            for i in 0..5 {
                let path = drive.join(format!("{i}.mp4"));
                guard.insert_file(path.to_str().unwrap(), 1, None).unwrap();
            }
        }
        for cancelled in [false, true] {
            let mut phases = Vec::new();
            let result = backfill_media_info_with_progress(
                &db,
                1,
                &AtomicBool::new(cancelled),
                |progress| phases.push(progress.phase),
            );
            let result = result.unwrap();
            assert_eq!((result.processed, result.cancelled), (0, cancelled));
            assert_eq!(phases, ["started", if cancelled { "cancelled" } else { "finished" }]);
        }
    }
}
