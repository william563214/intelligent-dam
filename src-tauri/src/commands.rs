use crate::connectivity::{self, ConnectivityReport};
use crate::database::{
    BatchEditFilesMetadataRequest, BatchEditFilesMetadataResult, CategoryListItem,
    CategoryListQuery, CodecDistribution, Database, ErrorLogEntry, FileDetail, FileWithMetadata,
    LibraryPendingCounts, LibraryQuery, LibraryQueryResult, Metadata, ScrapeChoicePending, Tag,
};
use crate::folder_tree::FolderTreeNode;
use crate::ffmpeg;
use crate::file_open::{resolve_existing_library_path, PathOpener, SystemPathOpener};
use crate::file_status;
use crate::moving::{self, Work};
use crate::path_template::{self, TemplateContext};
use crate::pipeline::{self, PipelineOptions};
use crate::scanner::{
    self, MediaInfoBackfillResult, ScanCoverProgressEvent, ScanMediaInfoProgressEvent,
    ScanPhashProgressEvent, ScanSpriteProgressEvent, ScanWalkOptions,
};
use crate::scraper::{
    avdc_work_dir, no_source_set_up, scrape_metadata, to_scrape_merge_input, ScrapeRunResult,
};
use crate::settings::{
    merge_secret_fields_on_save, parse_env_queue_concurrency, parse_env_queue_max_attempts,
    public_settings_snapshot, sanitize_error_message, settings_secrets, AppSettings,
    MediaGenOptions, SettingsStore,
};
use crate::studio_fold::StudioNames;
use crate::task_queue::{TaskQueue, TaskQueueStatus};
use crate::theporndb::{picked_to_scraped, ScrapeCandidate};
use crate::watcher::{self, WatcherManager, WatcherStatus};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Serialize, Deserialize)]
pub struct ScanResult {
    pub imported_count: usize,
    /// Folders or files that could not be read; ErrorLog says why
    pub unreadable_count: usize,
    pub file_ids: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScrapeResult {
    pub success: bool,
    pub metadata: Option<Metadata>,
    pub tags: Option<Vec<Tag>>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filled_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_batch_id: Option<i64>,
    /// Present when ThePornDB (or similar) needs a manual pick (#103).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<ScrapeCandidate>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_choice: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineOptionsInput {
    pub enable_scrape: Option<bool>,
    pub enable_move: Option<bool>,
    pub enable_preview: Option<bool>,
}

impl PipelineOptionsInput {
    pub fn into_options(self) -> PipelineOptions {
        PipelineOptions {
            enable_scrape: self.enable_scrape.unwrap_or(true),
            enable_move: self.enable_move.unwrap_or(true),
            enable_preview: self.enable_preview.unwrap_or(true),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueResult {
    pub job_ids: Vec<u64>,
    pub enqueued: usize,
    /// Already done, already queued, missing, or waiting for the user
    pub skipped: usize,
    /// Files past the limit of one request; the user has to ask again for these
    pub not_queued: Vec<i64>,
    /// Why one-click organize could not do more, for the user
    pub notice: Option<String>,
}

/// Who chose the files to enqueue
#[derive(Clone, Copy, PartialEq)]
enum PickedBy {
    /// A failed scrape is tried again
    User,
    App,
    /// The whole library
    OneClick,
}

/// Cap one-click / batch enqueue size to avoid unbounded queue growth
#[allow(non_upper_case_globals)]
const max_batch_enqueue: usize = 500;

#[allow(non_upper_case_globals)]
const env_max_batch_enqueue: &str = "IDAM_MAX_BATCH_ENQUEUE";

fn batch_enqueue_limit() -> usize {
    match std::env::var(env_max_batch_enqueue) {
        Ok(v) => v
            .trim()
            .parse::<usize>()
            .unwrap_or(max_batch_enqueue)
            .max(1),
        Err(_) => max_batch_enqueue,
    }
}

/// Resolve a user-picked path to an absolute canonical form when possible
pub fn canonicalize_user_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match std::path::Path::new(trimmed).canonicalize() {
        Ok(p) => p.to_string_lossy().to_string(),
        Err(_) => trimmed.to_string(),
    }
}

fn normalize_scan_directories(dirs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for dir in dirs {
        let canon = canonicalize_user_path(dir);
        if canon.is_empty() {
            continue;
        }
        if out.iter().any(|existing: &String| {
            existing == &canon || std::path::Path::new(existing) == std::path::Path::new(&canon)
        }) {
            continue;
        }
        out.push(canon);
    }
    out
}

fn ensure_queue_ready(
    queue: &TaskQueue,
    app: Option<&AppHandle>,
    db: &Arc<Mutex<Database>>,
) -> Result<(), String> {
    match app {
        Some(app) => {
            let suppressions = queue.path_suppressions()?;
            queue.bind_and_start(app.clone(), Arc::clone(db), suppressions)
        }
        // Integration tests: bind DB only so enqueue accounting works without workers
        None => queue.bind_database(Arc::clone(db)),
    }
}

fn log_command_error(
    db: &Arc<Mutex<Database>>,
    category: &str,
    file_id: Option<i64>,
    path: Option<&str>,
    message: &str,
) {
    if let Ok(guard) = db.lock() {
        if let Err(e) = guard.insert_error_log(category, file_id, path, message, None) {
            eprintln!("commands: failed to write ErrorLog: {}", e);
        }
    }
}

fn scan_walk_options_from_settings(settings: &AppSettings) -> ScanWalkOptions {
    ScanWalkOptions {
        exclude_patterns: settings.scan_exclude_patterns.clone(),
    }
}

/// Scan one directory and ingest into the shared DB (phash best-effort).
///
/// Pass `Some(app)` to emit `scan-phash-progress` events during batched writes.
#[cfg(any(test, feature = "test-support"))]
pub async fn scan_directory(
    path: String,
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    settings: &AppSettings,
    app: Option<&AppHandle>,
) -> Result<ScanResult, String> {
    scan_multiple_directories(vec![path], db, queue, settings, app).await
}

/// Scan multiple directories and ingest. Empty `paths` is an error.
///
/// Pass `Some(app)` to emit `scan-phash-progress` events during batched writes.
pub async fn scan_multiple_directories(
    paths: Vec<String>,
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    settings: &AppSettings,
    app: Option<&AppHandle>,
) -> Result<ScanResult, String> {
    if paths.is_empty() {
        return Err("No directories provided".to_string());
    }
    let _scanning = moving::try_claim(db, Work::Scan)
        .map_err(|_| "正在還原備份，請等它完成後再掃描".to_string())?;

    let walk = scan_walk_options_from_settings(settings);
    // Directory walk off the async runtime; no DB lock held.
    let scanned = tokio::task::spawn_blocking(move || {
        scanner::scan_directories_with_options(&paths, &walk)
    })
    .await
    .map_err(|e| format!("Scan task join failed: {}", e))?;

    if !scanned.unreadable.is_empty() {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        // Enough to see the pattern without flooding the log
        for problem in scanned.unreadable.iter().take(20) {
            let _ = guard.insert_error_log_with_level("scan", None, None, problem, None, "warn");
        }
    }
    let mut result = finish_scan_import(db, queue, scanned.files, settings, app).await?;
    result.unreadable_count = scanned.unreadable.len();
    Ok(result)
}

fn emit_scan_phash_progress(app: Option<&AppHandle>, payload: ScanPhashProgressEvent) {
    if let Some(app) = app {
        let _ = app.emit(scanner::scan_phash_progress_event, payload);
    }
}

fn emit_scan_cover_progress(app: Option<&AppHandle>, payload: ScanCoverProgressEvent) {
    if let Some(app) = app {
        let _ = app.emit(scanner::scan_cover_progress_event, payload);
    }
}

fn emit_scan_sprite_progress(app: Option<&AppHandle>, payload: ScanSpriteProgressEvent) {
    if let Some(app) = app {
        let _ = app.emit(scanner::scan_sprite_progress_event, payload);
    }
}

fn resolve_app_data_dir(app: Option<&AppHandle>) -> PathBuf {
    if let Some(app) = app {
        if let Ok(dir) = app.path().app_data_dir() {
            return dir;
        }
    }
    std::env::temp_dir().join("intelligent_dam_appdata")
}

fn resolve_cover_output_dir(app: Option<&AppHandle>) -> PathBuf {
    scanner::cover_output_dir(&resolve_app_data_dir(app))
}

fn resolve_sprite_output_dir(app: Option<&AppHandle>) -> PathBuf {
    scanner::sprite_output_dir(&resolve_app_data_dir(app))
}

fn emit_scan_media_info_progress(app: Option<&AppHandle>, payload: ScanMediaInfoProgressEvent) {
    if let Some(app) = app {
        let _ = app.emit(scanner::scan_media_info_progress_event, payload);
    }
}

async fn finish_scan_import(
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    scanned: Vec<scanner::ScannedFile>,
    settings: &AppSettings,
    app: Option<&AppHandle>,
) -> Result<ScanResult, String> {
    let suppressions = queue.path_suppressions().ok();
    let supp_ref = suppressions.as_deref();

    let max_distance = settings.effective_near_phash_max_distance();

    // Heal rows left processing after a crash that already stored phash.
    {
        let db = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        if let Err(e) = scanner::recover_interrupted_phash_processing(&db) {
            eprintln!("warn: recover interrupted phash processing: {e:#}");
        }
    }

    // Short locks: a large library takes many seconds, and everything else waits
    let (mut imported, mut jobs) = (Vec::new(), Vec::new());
    let mut hashing = std::collections::HashSet::new();
    for part in scanned.chunks(100) {
        {
            let db = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            // Only-new vs force-rescan (#96)
            let part =
                scanner::filter_scanned_for_rescan_mode(&db, part, settings.scan_force_rescan)
                    .map_err(|e| format!("Scan filter failed: {}", e))?;
            // Insert rows (null phash ok; COALESCE keeps existing).
            // Pass compute_phash so disabled mode never marks processing (#96 B2).
            let (rows, hashes) = scanner::import_files_pending_phash(
                &db,
                &part,
                supp_ref,
                settings.scan_compute_phash,
            )
            .map_err(|e| format!("Import failed: {}", e))?;
            imported.extend(rows);
            jobs.extend(hashes.into_iter().filter(|job| hashing.insert(job.file_id)));
        }
        // The lock is not fair: without a pause the next part takes it right back
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }

    // ffprobe media info outside the async runtime; failures leave fields empty (#130)
    {
        let db_for_media = Arc::clone(db);
        let imported_for_media = imported.clone();
        let app_for_media = app.cloned();
        let media_result = tokio::task::spawn_blocking(move || {
            scanner::fill_media_info_for_imported_with_progress(
                &db_for_media,
                &imported_for_media,
                |progress| emit_scan_media_info_progress(app_for_media.as_ref(), progress),
            )
        })
        .await;
        match media_result {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                eprintln!("warn: scan media info fill failed: {e:#}");
            }
            Err(e) => {
                eprintln!("warn: scan media info task join failed: {e}");
            }
        }
    }

    let total = jobs.len();
    emit_scan_phash_progress(
        app,
        ScanPhashProgressEvent {
            completed: 0,
            total,
            current_path: jobs
                .first()
                .and_then(|j| j.path.to_str().map(|s| s.to_string())),
            file_id: jobs.first().map(|j| j.file_id),
            phase: "started".into(),
        },
    );

    // ffmpeg phash outside the async runtime; each batch writes before the next
    // compute so near-dup sees prior hashes and crashes keep partial progress.
    if !jobs.is_empty() {
        let batch_size = scanner::phash_batch_size_from_env();
        let db_for_phash = Arc::clone(db);
        let suppressions_for_phash = suppressions.clone();
        let app_for_phash = app.cloned();
        let completed_shared = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let completed_for_worker = Arc::clone(&completed_shared);
        let join_result = tokio::task::spawn_blocking(move || {
            scanner::process_phash_jobs_in_batches(
                &db_for_phash,
                &jobs,
                suppressions_for_phash.as_deref(),
                max_distance,
                batch_size,
                |progress| {
                    completed_for_worker
                        .store(progress.completed, std::sync::atomic::Ordering::SeqCst);
                    // Map helper phases onto the UI event phase name.
                    let phase = match progress.phase {
                        "before_batch" | "after_batch" => "batch",
                        other => other,
                    };
                    emit_scan_phash_progress(
                        app_for_phash.as_ref(),
                        ScanPhashProgressEvent {
                            completed: progress.completed,
                            total: progress.total,
                            current_path: progress
                                .current_path
                                .and_then(|p| p.to_str().map(|s| s.to_string())),
                            file_id: progress.file_id,
                            phase: phase.into(),
                        },
                    );
                },
            )
            .map_err(|e| format!("Failed to write phash: {}", e))
        })
        .await;

        let phash_outcome = match join_result {
            Ok(inner) => inner,
            Err(e) => {
                // Join failure must still unblock the UI (same as batch Err).
                let completed = completed_shared.load(std::sync::atomic::Ordering::SeqCst);
                emit_scan_phash_progress(
                    app,
                    scanner::scan_phash_terminal_progress(completed, total, true),
                );
                return Err(format!("Phash task join failed: {}", e));
            }
        };

        match phash_outcome {
            Ok(_outcomes) => {
                emit_scan_phash_progress(
                    app,
                    scanner::scan_phash_terminal_progress(total, total, false),
                );
            }
            Err(e) => {
                let completed = completed_shared.load(std::sync::atomic::Ordering::SeqCst);
                emit_scan_phash_progress(
                    app,
                    scanner::scan_phash_terminal_progress(completed, total, true),
                );
                return Err(e);
            }
        }
    } else {
        emit_scan_phash_progress(app, scanner::scan_phash_terminal_progress(0, 0, false));
    }

    // Drop ids removed by phash near-dedup; unique by path upsert
    let file_ids: Vec<i64> = {
        let db = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        let mut seen = std::collections::HashSet::new();
        imported
            .into_iter()
            .map(|e| e.file_id)
            .filter(|id| seen.insert(*id) && db.get_file_by_id(*id).is_ok())
            .collect()
    };

    // Best-effort cover frames in the background; scan returns immediately
    if settings.scan_generate_cover && !file_ids.is_empty() {
        let db_for_cover = Arc::clone(db);
        let ids_for_cover = file_ids.clone();
        let app_for_cover = app.cloned();
        let cover_dir = resolve_cover_output_dir(app);
        let media_options = MediaGenOptions::from(settings);
        let total = ids_for_cover.len();
        // The scan returns before the covers are done, and they are saved by file id
        let scanning = moving::try_claim(db, Work::Scan).ok();
        emit_scan_cover_progress(
            app,
            ScanCoverProgressEvent {
                completed: 0,
                total,
                file_id: ids_for_cover.first().copied(),
                phase: "started".into(),
            },
        );
        tokio::task::spawn_blocking(move || {
            let _scanning = scanning;
            // Emit failed on panic / early unwind so FileBrowser still refreshes
            struct CoverEmitGuard {
                app: Option<AppHandle>,
                total: usize,
                armed: bool,
            }
            impl Drop for CoverEmitGuard {
                fn drop(&mut self) {
                    if self.armed {
                        emit_scan_cover_progress(
                            self.app.as_ref(),
                            ScanCoverProgressEvent {
                                completed: 0,
                                total: self.total,
                                file_id: None,
                                phase: "failed".into(),
                            },
                        );
                    }
                }
            }

            let mut guard = CoverEmitGuard {
                app: app_for_cover.clone(),
                total,
                armed: true,
            };

            let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scanner::ensure_scan_covers(
                    &db_for_cover,
                    &ids_for_cover,
                    &cover_dir,
                    media_options,
                )
            }));

            match panic_result {
                Ok(outcomes) => {
                    let mut completed = 0usize;
                    for (file_id, outcome) in &outcomes {
                        completed = completed.saturating_add(1);
                        match outcome {
                            scanner::ScanCoverOutcome::Written(path) => {
                                eprintln!("scan cover written for #{file_id}: {path}");
                            }
                            scanner::ScanCoverOutcome::SkippedExisting => {}
                            scanner::ScanCoverOutcome::Failed(msg) => {
                                eprintln!("warn: scan cover skipped for #{file_id}: {msg}");
                            }
                        }
                        emit_scan_cover_progress(
                            app_for_cover.as_ref(),
                            ScanCoverProgressEvent {
                                completed,
                                total,
                                file_id: Some(*file_id),
                                phase: "progress".into(),
                            },
                        );
                    }
                    guard.armed = false;
                    emit_scan_cover_progress(
                        app_for_cover.as_ref(),
                        ScanCoverProgressEvent {
                            completed: total,
                            total,
                            file_id: None,
                            phase: "finished".into(),
                        },
                    );
                }
                Err(_) => {
                    eprintln!("warn: scan cover worker panicked; emitting failed");
                    // Drop emits failed
                }
            }
        });
    }

    // Sprite generation goes through the task queue (respects concurrency) as
    // preview-only pipeline jobs so scan does not stampede ffmpeg and does not
    // race a later step_preview on the same file (#96).
    if settings.scan_generate_sprite && !file_ids.is_empty() {
        let needing_sprite = {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            let mut ids = Vec::new();
            for &file_id in &file_ids {
                let has = guard
                    .get_metadata(file_id)
                    .ok()
                    .flatten()
                    .and_then(|m| m.sprite_sheet_path)
                    .map(|p| !p.trim().is_empty())
                    .unwrap_or(false);
                if !has {
                    ids.push(file_id);
                }
            }
            ids
        };
        if !needing_sprite.is_empty() {
            let total = needing_sprite.len();
            emit_scan_sprite_progress(
                app,
                ScanSpriteProgressEvent {
                    completed: 0,
                    total,
                    file_id: needing_sprite.first().copied(),
                    phase: "started".into(),
                },
            );
            if let Some(app_handle) = app {
                if let Err(e) = ensure_queue_ready(queue, Some(app_handle), db) {
                    eprintln!("warn: queue not ready for scan sprites: {e}");
                } else {
                    let base = PipelineOptions {
                        enable_scrape: false,
                        enable_move: false,
                        enable_preview: true,
                    };
                    let mut completed = 0usize;
                    for file_id in needing_sprite {
                        let options = {
                            let guard = db.lock().map_err(|e| {
                                format!("Database lock error: {}", e)
                            })?;
                            pipeline::options_for_existing_file(
                                &guard,
                                file_id,
                                &base,
                                Some(settings),
                            )
                            .unwrap_or_else(|_| base.clone())
                        };
                        if options.is_noop() {
                            completed = completed.saturating_add(1);
                            continue;
                        }
                        match queue.enqueue_pipeline(file_id, options, None) {
                            Ok(job_id) => {
                                eprintln!(
                                    "scan: enqueued sprite/preview job {job_id} for file {file_id}"
                                );
                            }
                            Err(e) => {
                                eprintln!(
                                    "warn: scan sprite enqueue failed for #{file_id}: {e}"
                                );
                            }
                        }
                        completed = completed.saturating_add(1);
                        emit_scan_sprite_progress(
                            app,
                            ScanSpriteProgressEvent {
                                completed,
                                total,
                                file_id: Some(file_id),
                                phase: "progress".into(),
                            },
                        );
                    }
                }
            }
            emit_scan_sprite_progress(
                app,
                ScanSpriteProgressEvent {
                    completed: total,
                    total,
                    file_id: None,
                    phase: "finished".into(),
                },
            );
        }
    }

    // Light missing/ready reconcile after scan so query paths stay read-only (#136 N3)
    {
        let db = Arc::clone(db);
        let reconcile = move || crate::missing_reconcile::reconcile_missing_files(&db);
        match tokio::task::spawn_blocking(reconcile).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("warn: post-scan missing reconcile failed: {e:#}"),
            Err(e) => eprintln!("warn: post-scan missing reconcile join failed: {e}"),
        }
    }

    Ok(ScanResult {
        imported_count: file_ids.len(),
        unreadable_count: 0,
        file_ids,
    })
}

/// List library files with metadata and tags.
pub fn get_all_files(db: &Arc<Mutex<Database>>) -> Result<Vec<FileWithMetadata>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.get_files_with_metadata()
        .map_err(|e| format!("Failed to get files: {}", e))
}

/// Filtered / sorted / paginated library query (#99)
pub fn query_library(
    db: &Arc<Mutex<Database>>,
    query: LibraryQuery,
) -> Result<LibraryQueryResult, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.query_library(&query)
        .map_err(|e| format!("Failed to query library: {}", e))
}

/// All matching file ids for current library filters ignoring pagination (#110)
pub fn list_filtered_file_ids(
    db: &Arc<Mutex<Database>>,
    query: LibraryQuery,
) -> Result<Vec<i64>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_filtered_file_ids(&query)
        .map_err(|e| format!("Failed to list filtered file ids: {}", e))
}

/// Batch edit tags / actors / studio in one SQLite transaction (#110)
pub fn batch_edit_files_metadata(
    db: &Arc<Mutex<Database>>,
    request: BatchEditFilesMetadataRequest,
) -> Result<BatchEditFilesMetadataResult, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.batch_edit_files_metadata(&request)
        .map_err(|e| format!("Failed to batch edit metadata: {}", e))
}

/// Pending-attention counts for library filter chips (#134)
pub fn query_library_pending_counts(
    db: &Arc<Mutex<Database>>,
    query: LibraryQuery,
) -> Result<LibraryPendingCounts, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.query_library_pending_counts(&query)
        .map_err(|e| format!("Failed to query library pending counts: {}", e))
}

/// Load parked ThePornDB multi-match for a file (#134)
pub fn get_scrape_choice_pending(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
) -> Result<Option<ScrapeChoicePending>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.get_scrape_choice_pending(file_id)
        .map_err(|e| format!("Failed to get scrape choice pending: {}", e))
}

/// Single-file detail for the detail page (#132)
pub fn get_file_detail(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
) -> Result<Option<FileDetail>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.get_file_detail(file_id)
        .map_err(|e| format!("Failed to get file detail: {}", e))
}

/// List tags for library filter toolbar (#99 / #101 foundation)
pub fn list_tags(db: &Arc<Mutex<Database>>, category: Option<String>) -> Result<Vec<Tag>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    let category_ref = category.as_deref();
    db.list_tags(category_ref)
        .map_err(|e| format!("Failed to list tags: {}", e))
}

/// List distinct studios for library filter toolbar (#99 / #101 foundation)
pub fn list_studios(db: &Arc<Mutex<Database>>) -> Result<Vec<String>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_studios()
        .map_err(|e| format!("Failed to list studios: {}", e))
}

/// Tag category rows with file counts (#101)
pub fn list_tag_categories(
    db: &Arc<Mutex<Database>>,
    query: CategoryListQuery,
) -> Result<Vec<CategoryListItem>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_tag_categories(&query)
        .map_err(|e| format!("Failed to list tag categories: {}", e))
}

/// Actor category rows with file counts (#101)
pub fn list_actor_categories(
    db: &Arc<Mutex<Database>>,
    query: CategoryListQuery,
) -> Result<Vec<CategoryListItem>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_actor_categories(&query)
        .map_err(|e| format!("Failed to list actor categories: {}", e))
}

/// Studio category rows with file counts (#101)
pub fn list_studio_categories(
    db: &Arc<Mutex<Database>>,
    query: CategoryListQuery,
) -> Result<Vec<CategoryListItem>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_studio_categories(&query)
        .map_err(|e| format!("Failed to list studio categories: {}", e))
}

/// Folder tree from indexed paths grouped by scan roots (#100)
pub fn get_folder_tree(
    db: &Arc<Mutex<Database>>,
    settings_store: &Mutex<SettingsStore>,
) -> Result<Vec<FolderTreeNode>, String> {
    let settings = get_settings(settings_store).unwrap_or_default();
    let paths = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?
        .list_indexed_file_paths()
        .map_err(|e| format!("Failed to build folder tree: {}", e))?;
    // Can ask a network drive about paths, so without the lock
    Ok(crate::folder_tree::build_folder_tree(
        &paths,
        &settings.scan_directories,
    ))
}

/// Default / max batch size for media-info backfill (#130)
#[allow(non_upper_case_globals)]
const default_media_info_backfill_limit: usize = 50;
#[allow(non_upper_case_globals)]
const max_media_info_backfill_limit: usize = 500;

fn clamp_media_info_backfill_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(default_media_info_backfill_limit)
        .clamp(1, max_media_info_backfill_limit)
}

/// Single-flight lock for command-driven media-info backfill (#140 B1)
#[allow(non_upper_case_globals)]
static media_info_backfill_running: AtomicBool = AtomicBool::new(false);
/// Cancel token owned by the active command-layer backfill run (#140 B1 / B2)
#[allow(non_upper_case_globals)]
static media_info_backfill_cancel: AtomicBool = AtomicBool::new(false);

/// RAII guard: clears cancel + running on drop (success, error, or panic)
struct MediaInfoBackfillRunGuard;

impl MediaInfoBackfillRunGuard {
    fn try_acquire() -> Result<Self, String> {
        media_info_backfill_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "Media info backfill already running".to_string())?;
        // Only clear cancel after we own the run so a racing cancel cannot be wiped
        media_info_backfill_cancel.store(false, Ordering::SeqCst);
        Ok(Self)
    }
}

impl Drop for MediaInfoBackfillRunGuard {
    fn drop(&mut self) {
        media_info_backfill_cancel.store(false, Ordering::SeqCst);
        media_info_backfill_running.store(false, Ordering::SeqCst);
    }
}

/// Backfill ffprobe media fields for rows that still lack them (#130 / #140 N5).
/// Pass `app` to emit `backfill-media-info-progress` events.
/// Rejects concurrent starts (#140 B1); cancel via [`cancel_backfill_media_info`].
pub fn backfill_media_info(
    db: &Arc<Mutex<Database>>,
    limit: Option<usize>,
    app: Option<&AppHandle>,
) -> Result<MediaInfoBackfillResult, String> {
    let _guard = MediaInfoBackfillRunGuard::try_acquire()?;
    let _claim = claim_enqueue(db)?;
    let limit = clamp_media_info_backfill_limit(limit);
    scanner::backfill_media_info_with_progress(db, limit, &media_info_backfill_cancel, |progress| {
        if let Some(app) = app {
            let _ = app.emit(scanner::backfill_media_info_progress_event, progress);
        }
    })
    .map_err(|e| format!("Media info backfill failed: {e}"))
}

/// Cooperative cancel for an in-flight media-info backfill (#140 N5)
pub fn cancel_backfill_media_info() {
    media_info_backfill_cancel.store(true, Ordering::SeqCst);
}

/// Aggregate video / audio codec and container counts (#130).
pub fn query_codec_distribution(db: &Arc<Mutex<Database>>) -> Result<CodecDistribution, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.query_codec_distribution()
        .map_err(|e| format!("Failed to query codec distribution: {e}"))
}

/// Outcome of confirming or ignoring a near-phash suspicion.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ResolveSuspectedOutcome {
    /// DB record removed; disk file left in place; permanent tombstone written.
    Confirmed { file_id: i64 },
    /// Suspicion cleared; file restored to ready (pipeline may be enqueued).
    Ignored {
        file: Box<FileWithMetadata>,
        pipeline_enqueued: bool,
    },
}

/// Confirm or ignore a near-phash suspected duplicate.
///
/// - `confirm`: atomic tombstone + resolve + delete; PathSuppress only after COMMIT
/// - `ignore`: mark ignored, set ready; optionally enqueue pipeline when args provided
pub fn resolve_suspected_duplicate_with_enqueue(
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    file_id: i64,
    action: &str,
    app: Option<&AppHandle>,
    settings: Option<&AppSettings>,
    pipeline: Option<PipelineOptions>,
) -> Result<ResolveSuspectedOutcome, String> {
    let action = action.trim().to_lowercase();
    if action != "confirm" && action != "ignore" {
        return Err(format!(
            "invalid action '{action}' (expected confirm or ignore)"
        ));
    }

    let suppressions = queue.path_suppressions().ok();

    if action == "confirm" {
        let orphan_path = {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            guard
                .confirm_suspected_duplicate(file_id)
                .map_err(|e| format!("Failed to confirm duplicate: {}", e))?
        };
        // PathSuppress only after COMMIT succeeded
        if let Some(supp) = suppressions {
            supp.suppress(std::path::Path::new(&orphan_path));
        }
        return Ok(ResolveSuspectedOutcome::Confirmed { file_id });
    }

    // ignore
    {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        let file = guard
            .get_file_by_id(file_id)
            .map_err(|e| format!("File not found: {}", e))?;
        // The status alone does not tell: an offline drive replaces it with missing, then ready
        if guard
            .get_pending_suspected_duplicate(file_id)
            .map_err(|e| format!("Failed to read suspicion: {}", e))?
            .is_none()
        {
            return Err(if file.status == file_status::suspected_duplicate {
                format!("no pending suspicion for file {file_id}")
            } else {
                format!(
                    "file {} is not suspected_duplicate (status={})",
                    file_id, file.status
                )
            });
        }
        guard
            .resolve_suspected_duplicate(file_id, "ignored")
            .map_err(|e| format!("Failed to resolve suspicion: {}", e))?;
    }

    let mut pipeline_enqueued = false;
    if let (Some(settings), Some(opts)) = (settings, pipeline) {
        if !opts.is_noop() {
            match enqueue_pipeline_jobs(app, db, queue, settings, vec![file_id], opts) {
                Ok(result) => {
                    pipeline_enqueued = result.enqueued > 0;
                }
                Err(e) => {
                    eprintln!(
                        "resolve_suspected: ignore enqueue pipeline failed for {}: {}",
                        file_id, e
                    );
                }
            }
        }
    }

    Ok(ResolveSuspectedOutcome::Ignored {
        file: Box::new(reload_file_with_metadata(db, file_id)?),
        pipeline_enqueued,
    })
}

/// Settings template preview result (#40)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewTemplateResult {
    pub rendered_path: String,
    pub template: String,
    pub base_dir: String,
}

/// Render `output_template` with sample (or provided) context for Settings preview.
pub fn preview_output_template(
    template: &str,
    base_dir: Option<&str>,
) -> Result<PreviewTemplateResult, String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err("output_template is empty".to_string());
    }
    let base = base_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/library");
    let ctx = TemplateContext::sample();
    let dest = path_template::render_output_path(trimmed, &ctx, Path::new(base))
        .map_err(|e| format!("Failed to preview template: {e:#}"))?;
    let rendered_path = dest.to_string_lossy().to_string();
    Ok(PreviewTemplateResult {
        rendered_path,
        template: trimmed.to_string(),
        base_dir: base.to_string(),
    })
}

/// Outcome of resolving a template path collision (#40).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ResolvePathCollisionOutcome {
    Suffix {
        file: Box<FileWithMetadata>,
        new_path: String,
    },
    Skip {
        file: Box<FileWithMetadata>,
    },
    Overwrite {
        file: Box<FileWithMetadata>,
        new_path: String,
        /// Where the replaced file still is when it could not go to the recycle bin
        kept_old_file: Option<String>,
    },
}

/// Resolve a pending path collision: `suffix` | `skip` | `overwrite`.
///
/// Overwrite requires `confirmed == true` (frontend confirm dialog). So does a skip that gives up
/// the old video of an interrupted overwrite.
/// `to_trash` takes the replaced file; if it fails, that file stays as `.idam-bak`.
pub fn resolve_path_collision(
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    file_id: i64,
    action: &str,
    confirmed: bool,
    to_trash: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<ResolvePathCollisionOutcome, String> {
    let action = action.trim().to_lowercase();
    if action != "suffix" && action != "skip" && action != "overwrite" {
        return Err(format!(
            "invalid action '{action}' (expected suffix, skip, or overwrite)"
        ));
    }
    if action == "overwrite" && !confirmed {
        return Err("overwrite requires confirmed=true".to_string());
    }

    // One at a time: a second click waits here, then finds the collision already resolved
    #[allow(non_upper_case_globals)]
    static resolving: Mutex<()> = Mutex::new(());
    let _resolving = resolving.lock().unwrap_or_else(|e| e.into_inner());

    let _moving = moving::try_claim(db, Work::File(file_id))
        .map_err(|_| "這個檔案正在搬移，請等它完成後再試一次".to_string())?;

    // An earlier overwrite may have left its copy in the old video's place
    let interrupted = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?
        .get_pending_move_row(file_id)
        .map_err(|e| format!("Failed to read pending_move_to: {e}"))?;
    if let Some(row) = interrupted {
        let source_is_there = std::path::Path::new(&row.path).is_file();
        if source_is_there || action != "overwrite" {
            pipeline::recover_pending_move_for(db, file_id)
                .map_err(|e| format!("上次的搬移還沒收尾完成：{e:#}"))?;
            if let Err(refused) = pipeline::refuse_while_old_file_is_away(db, file_id) {
                if action != "skip" || !confirmed {
                    return Err(refused.to_string());
                }
                pipeline::give_up_old_file(db, file_id)
                    .map_err(|e| format!("Failed to give up the old file: {e:#}"))?;
            }
            let now = reload_file_with_metadata(db, file_id)?;
            if now.path_collision.is_none() {
                return Err(format!("上次的搬移已經完成，檔案在 {}", now.file.path));
            }
        }
    }

    let suppressions = queue.path_suppressions().ok();

    let (source, desired, source_path_str, mover_size, mover_phash, shown_occupant) = {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        let file = guard
            .get_file_by_id(file_id)
            .map_err(|e| format!("File not found: {}", e))?;
        let pending = guard
            .get_pending_path_collision(file_id)
            .map_err(|e| format!("Failed to read path collision: {}", e))?;
        // An offline drive replaces the status with missing, then ready.
        // Put it back: crash recovery of an overwrite looks at it.
        let restore_status = pending.is_some()
            && (file.status == file_status::ready || file.status == file_status::scrape_failed);
        if file.status != file_status::path_collision && !restore_status {
            return Err(format!(
                "file {} is not path_collision (status={})",
                file_id, file.status
            ));
        }
        let pending =
            pending.ok_or_else(|| format!("no pending path collision for file {file_id}"))?;
        if restore_status {
            guard
                .update_file_status(file_id, file_status::path_collision)
                .map_err(|e| format!("Failed to restore path collision status: {e}"))?;
        }
        let source = PathBuf::from(&file.path);
        (
            source,
            PathBuf::from(&pending.desired_path),
            file.path.clone(),
            file.size,
            file.phash.clone(),
            pending.occupant_file_id,
        )
    };

    match action.as_str() {
        "skip" => {
            if !source.is_file() {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                let _ = guard.update_file_status(file_id, file_status::missing);
                return Err(format!("File missing on disk: {}", source_path_str));
            }
            {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                guard
                    .resolve_path_collision(file_id, "skip")
                    .map_err(|e| format!("Failed to resolve path collision: {}", e))?;
            }
            let file = reload_file_with_metadata(db, file_id)?;
            Ok(ResolvePathCollisionOutcome::Skip {
                file: Box::new(file),
            })
        }
        "suffix" => {
            if !source.is_file() {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                let _ = guard.update_file_status(file_id, file_status::missing);
                return Err(format!("File missing on disk: {}", source_path_str));
            }
            // #59: suffix must also avoid paths already claimed in Files
            let dest = {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                path_template::unique_destination_avoiding(&desired, |candidate| {
                    if candidate.exists() {
                        return true;
                    }
                    let Some(s) = candidate.to_str() else {
                        return true;
                    };
                    guard
                        .find_file_occupying_path(s, file_id)
                        .ok()
                        .flatten()
                        .is_some()
                })
            };
            pipeline::finalize_move(db, file_id, &source, &dest, suppressions.as_deref())
                .map_err(|e| format!("Failed to move with suffix: {e:#}"))?;
            {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                guard
                    .resolve_path_collision(file_id, "suffix")
                    .map_err(|e| format!("Failed to resolve path collision: {}", e))?;
            }
            let new_path = dest.to_string_lossy().to_string();
            let file = reload_file_with_metadata(db, file_id)?;
            Ok(ResolvePathCollisionOutcome::Suffix {
                file: Box::new(file),
                new_path,
            })
        }
        "overwrite" => {
            if let Some(supp) = suppressions.as_ref() {
                supp.suppress(&desired);
            }

            // N4 / #59 / #66: crash after FS overwrite before DB commit leaves source gone,
            // desired holding mover bytes, and occupant often in `.idam-bak`. On restart,
            // finish the DB commit from pending_move_to (size/phash backup); keep bak.
            if !source.is_file() {
                return complete_crashed_overwrite(
                    db,
                    file_id,
                    &source_path_str,
                    &desired,
                    mover_size,
                    mover_phash.as_deref(),
                );
            }

            let desired_str = desired
                .to_str()
                .ok_or_else(|| "Destination path is not valid UTF-8".to_string())?
                .to_string();
            // #66: durable intent + optional source fs id before overwrite FS ops
            if !source.is_file() {
                return Err(format!("Source is not a file: {source_path_str}"));
            }
            // Another move may be bringing a video to this place, not saved yet
            let mut others = Vec::new();
            // Overwriting takes away the file there: it must be the one the user saw
            {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                let occupant = guard
                    .find_file_occupying_path(&desired_str, file_id)
                    .map_err(|e| format!("Failed to read destination: {e}"))?;
                if let Some(now) = occupant.as_ref().filter(|f| Some(f.id) != shown_occupant) {
                    guard
                        .mark_path_collision_atomic(file_id, &desired_str, Some(now.id))
                        .map_err(|e| format!("Failed to update path collision: {e}"))?;
                    return Err(format!(
                        "目的地的檔案已換成媒體庫 #{}（{}），尚未覆蓋。確認要取代它再按一次「覆蓋」",
                        now.id, now.path
                    ));
                }
                let place = |path: &str| {
                    let key = path_template::path_lookup_key(path);
                    if cfg!(any(windows, target_os = "macos")) {
                        key.to_ascii_lowercase()
                    } else {
                        key
                    }
                };
                let here = place(&desired_str);
                let coming = guard
                    .list_pending_moves()
                    .map_err(|e| format!("Failed to read pending moves: {e}"))?;
                let mut ids: Vec<i64> = coming
                    .iter()
                    .filter(|row| place(&row.pending_move_to) == here)
                    .map(|row| row.file_id)
                    .chain(occupant.map(|f| f.id))
                    .filter(|id| *id != file_id)
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                for id in ids {
                    // Held until the overwrite is done. What an old move left behind is not busy
                    others.push(moving::try_claim(db, Work::File(id)).map_err(|_| {
                        "目的地的影片正在搬移，請等它完成後再試一次".to_string()
                    })?);
                }
            }
            // Windows: missing index → None (size/phash only)
            let source_fs_id = path_template::read_fs_file_id(&source).unwrap_or_else(|e| {
                eprintln!(
                    "warn: source fs id unavailable ({source_path_str}): {e}; pending without fs id"
                );
                None
            });
            {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                guard
                    .set_pending_move_to(file_id, &desired_str, source_fs_id)
                    .map_err(|e| format!("Failed to set pending_move_to: {e}"))?;
            }

            // Filesystem next (backup occupant); commit clears pending_move_to
            let outcome = match path_template::move_file_overwrite(&source, &desired) {
                Ok(o) => o,
                Err(e) => {
                    // The new file may be the only one left, or the old one waits on a drive
                    // that is away: the next try finishes the move or puts the old one back
                    let kept = path_template::copy_was_kept(&e)
                        || path_template::old_file_not_put_back(&e);
                    if !kept {
                        if let Ok(guard) = db.lock() {
                            let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
                        }
                    }
                    let detail = format!("{e:#}");
                    let message = format!("Failed to overwrite move: {detail}");
                    // It names every file that stayed: .idam-bak, a finished copy
                    let path_for_log = desired.to_str().or_else(|| source.to_str());
                    if let Ok(guard) = db.lock() {
                        if let Err(log_err) = guard.insert_error_log(
                            "path_collision",
                            Some(file_id),
                            path_for_log,
                            &message,
                            Some(&detail),
                        ) {
                            eprintln!("commands: failed to write ErrorLog: {log_err}");
                        }
                    }
                    return Err(message);
                }
            };
            if let Some(supp) = suppressions.as_ref() {
                supp.suppress(&desired);
            }

            let new_path = desired_str;

            let commit = {
                let guard = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                guard.commit_path_collision_overwrite(
                    file_id,
                    &source_path_str,
                    &new_path,
                    outcome.case_only,
                )
            };

            if let Err(e) = commit {
                if let Err(rb) = path_template::restore_overwrite_files(
                    &source,
                    &desired,
                    outcome.backup.as_deref(),
                ) {
                    // Leave pending_move_to so startup can finish the commit
                    let bak_hint = outcome
                        .backup
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(no bak)".to_string());
                    let message = format!(
                        "overwrite commit failed and restore also failed; occupant may remain at {bak_hint}"
                    );
                    let detail = format!("{rb:#}");
                    if let Ok(guard) = db.lock() {
                        let path_for_log = outcome
                            .backup
                            .as_ref()
                            .and_then(|p| p.to_str())
                            .or_else(|| desired.to_str());
                        if let Err(log_err) = guard.insert_error_log(
                            "path_collision",
                            Some(file_id),
                            path_for_log,
                            &message,
                            Some(&detail),
                        ) {
                            eprintln!("commands: failed to write ErrorLog: {log_err}");
                        }
                    }
                    return Err(format!("{message}; commit: {e}; restore: {detail}"));
                }
                // FS restored to pre-overwrite — drop stale intent
                if let Ok(guard) = db.lock() {
                    let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
                }
                return Err(format!("Failed to commit overwrite: {e}"));
            }

            let mut kept_old_file = None;
            if let Some(backup) = outcome.backup.as_deref() {
                if let Err(reason) = to_trash(backup) {
                    let kept = backup.display().to_string();
                    if let Ok(guard) = db.lock() {
                        if let Err(log_err) = guard.insert_error_log(
                            "path_collision",
                            Some(file_id),
                            Some(&kept),
                            "overwrite done, but the replaced file could not go to the recycle bin and stays here",
                            Some(&reason),
                        ) {
                            eprintln!("commands: failed to write ErrorLog: {log_err}");
                        }
                    }
                    kept_old_file = Some(kept);
                }
            }
            pipeline::move_subtitles_along(db, file_id, &source, &desired);
            let file = reload_file_with_metadata(db, file_id)?;
            Ok(ResolvePathCollisionOutcome::Overwrite {
                file: Box::new(file),
                new_path,
                kept_old_file,
            })
        }
        _ => unreachable!(),
    }
}

/// Finish an overwrite whose filesystem step already succeeded before a crash (#59 N4 / B1 / #66)
///
/// Never auto-deletes `.idam-bak` — that file is the occupant's only copy until the
/// user cleans it up. Recovery accepts only the primary bak name.
///
/// Commit when pending matches desired AND size/phash match (and same-volume fs id
/// when recorded). Without pending, size/phash alone (legacy). Disagree → refuse
/// and keep pending.
fn complete_crashed_overwrite(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    source_path_str: &str,
    desired: &Path,
    mover_size: u64,
    mover_phash: Option<&str>,
) -> Result<ResolvePathCollisionOutcome, String> {
    let source = Path::new(source_path_str);
    // Offline volume: do not mark missing (same rule as #60 S4)
    if !pipeline::source_parent_reachable(source) {
        return Err(format!(
            "overwrite crash recovery deferred: source parent unreachable (retryable): {source_path_str}"
        ));
    }
    // S1: dest volume offline → keep pending
    if !pipeline::source_parent_reachable(desired) {
        return Err(format!(
            "overwrite crash recovery deferred: dest parent unreachable (retryable): {}",
            desired.display()
        ));
    }

    let bak = match path_template::lookup_occupant_bak(desired) {
        path_template::OccupantBakLookup::Ambiguous { extras } => {
            let detail = format!(
                "source={source_path_str} dest={} extras={extras:?}",
                desired.display()
            );
            if let Ok(guard) = db.lock() {
                let _ = guard.insert_error_log(
                    "path_collision",
                    Some(file_id),
                    desired.to_str(),
                    "overwrite crash recovery refused: multiple idam-bak candidates",
                    Some(&detail),
                );
            }
            return Err("overwrite crash recovery refused: multiple idam-bak candidates".into());
        }
        path_template::OccupantBakLookup::Primary(p) => Some(p),
        path_template::OccupantBakLookup::Missing => None,
    };

    if !desired.is_file() {
        if let Ok(guard) = db.lock() {
            let _ = guard.clear_pending_move_to_logged(file_id, Some(source_path_str));
            let _ = guard.update_file_status(file_id, file_status::missing);
        }
        return Err(format!(
            "File missing on disk and overwrite crash recovery not possible: {source_path_str}"
        ));
    }

    let new_path = desired
        .to_str()
        .ok_or_else(|| "Destination path is not valid UTF-8".to_string())?
        .to_string();
    let pending_row = {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        guard
            .get_pending_move_row(file_id)
            .map_err(|e| format!("Failed to read pending_move_to: {e}"))?
    };
    let pending_matches = pending_row
        .as_ref()
        .map(|r| {
            path_template::normalize_db_path(&r.pending_move_to)
                == path_template::normalize_db_path(&new_path)
        })
        .unwrap_or(false);
    let identity_matches = pipeline::dest_matches_mover_identity(desired, mover_size, mover_phash)
        .map_err(|e| format!("overwrite crash identity check failed: {e:#}"))?;

    // B1: pending alone is never enough; identity alone only when no pending row
    if pending_matches && !identity_matches {
        let dest_size = std::fs::metadata(desired).map(|m| m.len()).unwrap_or(0);
        let bak_hint = bak
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(no bak)".to_string());
        let detail = format!(
            "source={source_path_str} dest={} db_size={mover_size} dest_size={dest_size} phash={:?} bak={bak_hint}",
            desired.display(),
            mover_phash
        );
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log(
                "path_collision",
                Some(file_id),
                desired.to_str(),
                "overwrite crash recovery refused: pending set but destination does not match size/phash; keeping pending",
                Some(&detail),
            );
        }
        return Err(
            "overwrite crash recovery refused: pending set but destination does not match size/phash".into(),
        );
    }

    let allow = (pending_row.is_none() || pending_matches) && identity_matches;
    if !allow {
        let dest_size = std::fs::metadata(desired).map(|m| m.len()).unwrap_or(0);
        let bak_hint = bak
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(no bak)".to_string());
        let detail = format!(
            "source={source_path_str} dest={} db_size={mover_size} dest_size={dest_size} phash={:?} pending={:?} bak={bak_hint}",
            desired.display(),
            mover_phash,
            pending_row.as_ref().map(|r| r.pending_move_to.clone())
        );
        if let Ok(guard) = db.lock() {
            let _ = guard.insert_error_log(
                "path_collision",
                Some(file_id),
                desired.to_str(),
                "overwrite crash recovery refused: destination does not match recorded file",
                Some(&detail),
            );
        }
        return Err(
            "overwrite crash recovery refused: destination does not match recorded file".into(),
        );
    }

    // S3: same rules as pipeline::pending_fs_id_allows_commit — unreadable dest
    // id must refuse (not the previous `_ => {}` silent skip).
    if let Some(ref row) = pending_row {
        if let Err(msg) = pipeline::pending_fs_id_allows_commit(row, desired) {
            if let Ok(guard) = db.lock() {
                let _ = guard.insert_error_log(
                    "path_collision",
                    Some(file_id),
                    desired.to_str(),
                    "overwrite crash recovery refused: destination fs id does not match pending source; keeping pending",
                    Some(&msg),
                );
            }
            return Err(
                "overwrite crash recovery refused: destination fs id does not match pending source"
                    .into(),
            );
        }
    }

    let phash_note = mover_phash
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(none)");
    {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        guard
            .commit_path_collision_overwrite(file_id, source_path_str, &new_path, false)
            .map_err(|e| format!("Failed to commit crashed overwrite: {e}"))?;
        // B1: never auto-delete bak; surface path for manual cleanup (N2)
        let (message, bak_detail) = match bak.as_ref() {
            Some(p) => (
                "completed overwrite after crash before DB commit; occupant bak kept for manual cleanup",
                format!("bak={}", p.display()),
            ),
            None => (
                "completed overwrite after crash before DB commit; no bak (occupant already gone)",
                "bak=(none)".to_string(),
            ),
        };
        let pending_note = if pending_matches {
            "pending=matched+identity"
        } else {
            "pending=(none-identity-backup)"
        };
        let _ = guard.insert_error_log(
            "path_collision",
            Some(file_id),
            Some(&new_path),
            message,
            Some(&format!(
                "{bak_detail} {pending_note} size={mover_size} phash={phash_note}"
            )),
        );
    }
    pipeline::move_subtitles_along(db, file_id, source, desired);
    let file = reload_file_with_metadata(db, file_id)?;
    Ok(ResolvePathCollisionOutcome::Overwrite {
        file: Box::new(file),
        new_path,
        kept_old_file: bak.map(|p| p.display().to_string()),
    })
}

fn reload_file_with_metadata(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
) -> Result<FileWithMetadata, String> {
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .get_file_with_metadata(file_id)
        .map_err(|e| format!("Failed to reload file {file_id}: {e}"))
}

/// List confirmed-duplicate tombstones (Settings UI).
pub fn list_duplicate_tombstones(
    db: &Arc<Mutex<Database>>,
) -> Result<Vec<crate::database::DuplicateTombstone>, String> {
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .list_duplicate_tombstones()
        .map_err(|e| format!("Failed to list tombstones: {}", e))
}

/// Remove one tombstone by id (Settings UI).
pub fn remove_duplicate_tombstone(db: &Arc<Mutex<Database>>, id: i64) -> Result<bool, String> {
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .remove_duplicate_tombstone(id)
        .map_err(|e| format!("Failed to remove tombstone: {}", e))
}

/// Load settings from the store (defaults when missing).
pub fn get_settings(settings_store: &Mutex<SettingsStore>) -> Result<AppSettings, String> {
    let store = settings_store
        .lock()
        .map_err(|e| format!("Settings lock error: {}", e))?;
    store
        .load()
        .map_err(|e| format!("Failed to load settings: {}", e))
}

/// Reject relative organize root / exclude paths (#126 S1)
fn validate_organize_absolute_paths(settings: &AppSettings) -> Result<(), String> {
    if !settings.organize_output_root.is_empty()
        && !crate::path_template::is_absolute_user_path(&settings.organize_output_root)
    {
        return Err(
            "organize_output_root must be an absolute path (Windows drive or UNC included)".into(),
        );
    }
    for path in &settings.organize_exclude_paths {
        if !crate::path_template::is_absolute_user_path(path) {
            return Err(format!(
                "organize exclude path must be absolute (Windows drive or UNC included): {path}"
            ));
        }
    }
    if !settings.backup_dir.is_empty()
        && !crate::path_template::is_absolute_user_path(&settings.backup_dir)
    {
        return Err(
            "backup_dir must be an absolute path (Windows drive or UNC included)".into(),
        );
    }
    Ok(())
}

/// Normalize and persist settings (no secret wipe). Used by tests / helpers.
/// Empty API key fields keep the existing secret (#97).
#[cfg(any(test, feature = "test-support"))]
pub fn save_settings(
    settings_store: &Mutex<SettingsStore>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    save_settings_with_secret_opts(settings_store, settings, false, false)
}

/// Persist settings with optional secret clear flags for the Settings UI (#97).
pub fn save_settings_with_secret_opts(
    settings_store: &Mutex<SettingsStore>,
    mut settings: AppSettings,
    clear_stashdb_api_key: bool,
    clear_theporndb_api_token: bool,
) -> Result<AppSettings, String> {
    settings.scan_directories = normalize_scan_directories(&settings.scan_directories);
    if !settings.avdc_path.trim().is_empty() {
        settings.avdc_path = canonicalize_user_path(&settings.avdc_path);
    }
    settings.normalize_for_save();
    validate_organize_absolute_paths(&settings)?;
    if let Some(error) = crate::number_rules::first_rule_error(&settings.number_rules) {
        return Err(error);
    }
    if !settings.output_template.trim().is_empty() {
        path_template::validate_output_template(&settings.output_template)
            .map_err(|e| format!("{e:#}"))?;
    }

    let app_data_dir = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {}", e))?;
        // Keep server-side last_auto_backup_at_ms so a stale frontend value
        // cannot wipe the scheduler watermark (#111)
        // Empty key fields mean "keep existing" so the UI can omit secrets (#97)
        // Not being able to read them must stop the save, or they are gone
        let existing = store
            .load()
            .map_err(|e| format!("Failed to load settings: {e:#}"))?;
        settings.last_auto_backup_at_ms = existing.last_auto_backup_at_ms;
        merge_secret_fields_on_save(
            &mut settings,
            &existing,
            clear_stashdb_api_key,
            clear_theporndb_api_token,
        );
        store
            .save(&settings)
            .map_err(|e| format!("Failed to save settings: {}", e))?;
        store.app_data_dir().to_path_buf()
    };
    // #98: apply log level / file sink immediately after persist
    crate::app_log::configure(&app_data_dir, &settings);

    Ok(settings)
}

/// Create or fetch a tag id (command-layer wrapper around DB tag CRUD).
#[cfg(feature = "test-support")]
pub fn get_or_create_tag(
    db: &Arc<Mutex<Database>>,
    name: &str,
    category: Option<String>,
) -> Result<i64, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.get_or_create_tag(name, category)
        .map_err(|e| format!("Failed to get or create tag: {}", e))
}

/// Attach an existing tag to a file.
#[cfg(feature = "test-support")]
pub fn add_file_tag(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    tag_id: i64,
    confidence: f64,
) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.add_file_tag(file_id, tag_id, confidence)
        .map_err(|e| format!("Failed to add file tag: {}", e))
}

/// List tags for a file.
#[cfg(feature = "test-support")]
pub fn get_file_tags(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<Vec<Tag>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.get_file_tags(file_id)
        .map_err(|e| format!("Failed to list file tags: {}", e))
}

/// Clear all tags for a file.
#[cfg(feature = "test-support")]
pub fn clear_file_tags(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.clear_file_tags(file_id)
        .map_err(|e| format!("Failed to clear file tags: {}", e))
}

/// Insert an error log row (same path command failures use).
#[cfg(feature = "test-support")]
pub fn insert_error_log(
    db: &Arc<Mutex<Database>>,
    category: &str,
    file_id: Option<i64>,
    path: Option<&str>,
    message: &str,
    detail: Option<&str>,
) -> Result<i64, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.insert_error_log(category, file_id, path, message, detail)
        .map_err(|e| format!("Failed to insert error log: {}", e))
}

/// List recent error log entries.
pub fn get_error_logs(
    db: &Arc<Mutex<Database>>,
    limit: Option<i64>,
) -> Result<Vec<ErrorLogEntry>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_error_logs(limit.unwrap_or(100))
        .map_err(|e| format!("Failed to list error logs: {}", e))
}

/// List recent error log entries with optional severity filter (#98)
pub fn get_error_logs_filtered(
    db: &Arc<Mutex<Database>>,
    limit: Option<i64>,
    level: Option<String>,
) -> Result<Vec<ErrorLogEntry>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    let level_ref = level.as_deref();
    db.list_error_logs_filtered(limit.unwrap_or(100), level_ref)
        .map_err(|e| format!("Failed to list error logs: {}", e))
}

/// Clear all error log rows; returns deleted count.
pub fn clear_error_logs(db: &Arc<Mutex<Database>>) -> Result<usize, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.clear_error_logs()
        .map_err(|e| format!("Failed to clear error logs: {}", e))
}

#[tauri::command]
pub async fn scan_multiple_directories_command(
    paths: Vec<String>,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    app: AppHandle,
) -> Result<ScanResult, String> {
    let settings = get_settings(&settings_store)?;
    scan_multiple_directories(paths, &db, &queue, &settings, Some(&app)).await
}

#[tauri::command]
pub async fn get_all_files_command(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<FileWithMetadata>, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || get_all_files(&db_arc))
        .await
        .map_err(|e| format!("get_all_files join error: {e}"))?
}

#[tauri::command]
pub async fn query_library_command(
    query: LibraryQuery,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<LibraryQueryResult, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || query_library(&db_arc, query))
        .await
        .map_err(|e| format!("query_library join error: {e}"))?
}

#[tauri::command]
pub async fn list_filtered_file_ids_command(
    query: LibraryQuery,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<i64>, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || list_filtered_file_ids(&db_arc, query))
        .await
        .map_err(|e| format!("list_filtered_file_ids join error: {e}"))?
}

#[tauri::command]
pub async fn batch_edit_files_metadata_command(
    request: BatchEditFilesMetadataRequest,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<BatchEditFilesMetadataResult, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || batch_edit_files_metadata(&db_arc, request))
        .await
        .map_err(|e| format!("batch_edit_files_metadata join error: {e}"))?
}

#[tauri::command]
pub async fn query_library_pending_counts_command(
    query: LibraryQuery,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<LibraryPendingCounts, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || query_library_pending_counts(&db_arc, query))
        .await
        .map_err(|e| format!("query_library_pending_counts join error: {e}"))?
}

#[tauri::command]
pub async fn get_scrape_choice_pending_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Option<ScrapeChoicePending>, String> {
    get_scrape_choice_pending(&db, file_id)
}

#[tauri::command]
pub async fn backfill_media_info_command(
    app: AppHandle,
    limit: Option<usize>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<MediaInfoBackfillResult, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || backfill_media_info(&db_arc, limit, Some(&app)))
        .await
        .map_err(|e| format!("Media info backfill join failed: {e}"))?
}

#[tauri::command]
pub async fn cancel_backfill_media_info_command() -> Result<(), String> {
    cancel_backfill_media_info();
    Ok(())
}

#[tauri::command]
pub async fn query_codec_distribution_command(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<CodecDistribution, String> {
    query_codec_distribution(&db)
}

#[tauri::command]
pub async fn get_file_detail_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Option<FileDetail>, String> {
    get_file_detail(&db, file_id)
}

/// #133 Open a library file with the OS default player after DB + disk checks.
/// Uses Rust-side opener APIs (not webview `plugin:opener|open_path`), so
/// `opener:allow-open-path` is not granted in capabilities.
/// #109: release DB mutex before opener; bump play_count only after success.
#[tauri::command]
pub async fn open_with_default_player_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let path = resolve_existing_library_path(&db, file_id)?;
    SystemPathOpener.open_with_default_player(&path)?;
    let guard = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
    guard
        .record_file_play(file_id)
        .map_err(|e| format!("更新播放紀錄失敗：{e}"))?;
    Ok(())
}

/// #133 Reveal a library file in the system file explorer after DB + disk checks.
/// Same capability boundary as `open_with_default_player_command`.
/// Reveal must not increment play_count (#109).
#[tauri::command]
pub async fn reveal_in_explorer_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let path = resolve_existing_library_path(&db, file_id)?;
    SystemPathOpener.reveal_in_explorer(&path)
}

/// #109 Set or clear a file's 1..=5 star rating (`None` clears).
pub fn set_file_rating(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    rating: Option<i64>,
) -> Result<(), String> {
    let db = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
    db.set_file_rating(file_id, rating)
        .map_err(|e| format!("Failed to set file rating: {e}"))
}

#[tauri::command]
pub async fn set_file_rating_command(
    file_id: i64,
    rating: Option<i64>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    set_file_rating(&db, file_id, rating)
}

#[tauri::command]
pub async fn list_tags_command(
    category: Option<String>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<Tag>, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || list_tags(&db_arc, category))
        .await
        .map_err(|e| format!("list_tags join error: {e}"))?
}

#[tauri::command]
pub async fn list_studios_command(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<String>, String> {
    let db_arc = Arc::clone(&db);
    tokio::task::spawn_blocking(move || list_studios(&db_arc))
        .await
        .map_err(|e| format!("list_studios join error: {e}"))?
}

#[tauri::command]
pub async fn list_tag_categories_command(
    query: Option<CategoryListQuery>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<CategoryListItem>, String> {
    list_tag_categories(&db, query.unwrap_or_default())
}

#[tauri::command]
pub async fn list_actor_categories_command(
    query: Option<CategoryListQuery>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<CategoryListItem>, String> {
    list_actor_categories(&db, query.unwrap_or_default())
}

#[tauri::command]
pub async fn list_studio_categories_command(
    query: Option<CategoryListQuery>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<CategoryListItem>, String> {
    list_studio_categories(&db, query.unwrap_or_default())
}

#[tauri::command]
pub async fn get_folder_tree_command(
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<Vec<FolderTreeNode>, String> {
    get_folder_tree(&db, &settings_store)
}

#[tauri::command]
pub async fn resolve_suspected_duplicate_command(
    file_id: i64,
    action: String,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    app: AppHandle,
) -> Result<ResolveSuspectedOutcome, String> {
    // Without settings the file stays where it is, not where default rules put it
    let settings = get_settings(&settings_store)
        .map_err(|e| eprintln!("resolve_suspected: pipeline not enqueued for {file_id}: {e}"))
        .ok();
    let base = PipelineOptions::from_env();
    resolve_suspected_duplicate_with_enqueue(
        &db,
        &queue,
        file_id,
        &action,
        Some(&app),
        settings.as_ref(),
        Some(base),
    )
}

#[tauri::command(async)]
pub fn list_duplicate_tombstones_command(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<crate::database::DuplicateTombstone>, String> {
    list_duplicate_tombstones(&db)
}

#[tauri::command(async)]
pub fn remove_duplicate_tombstone_command(
    id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<bool, String> {
    remove_duplicate_tombstone(&db, id)
}

#[tauri::command]
pub fn preview_output_template_command(
    template: String,
    base_dir: Option<String>,
) -> Result<PreviewTemplateResult, String> {
    preview_output_template(&template, base_dir.as_deref())
}

/// Validate number rules and try them on a file name (#80)
#[tauri::command]
pub fn test_number_rules_command(
    rules: Vec<crate::number_rules::NumberRule>,
    file_name: String,
) -> crate::number_rules::NumberRuleTest {
    crate::number_rules::test_rules(&rules, &file_name)
}

#[tauri::command]
pub async fn resolve_path_collision_command(
    file_id: i64,
    action: String,
    confirmed: Option<bool>,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<ResolvePathCollisionOutcome, String> {
    let db = db.inner().clone();
    let queue = queue.inner().clone();
    // Can copy a whole video to another drive
    tokio::task::spawn_blocking(move || {
        resolve_path_collision(
            &db,
            &queue,
            file_id,
            &action,
            confirmed.unwrap_or(false),
            crate::duplicate_reclaim::move_to_trash,
        )
    })
    .await
    .map_err(|e| format!("resolve_path_collision join error: {e}"))?
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsResponse {
    #[serde(flatten)]
    pub settings: AppSettings,
    /// True when a StashDB ApiKey is stored locally (never return the raw key).
    #[serde(default)]
    pub has_stashdb_api_key: bool,
    /// True when a ThePornDB Bearer token is stored locally.
    #[serde(default)]
    pub has_theporndb_api_token: bool,
    /// This build knows where to send error reports (#81)
    #[serde(default)]
    pub error_reports_available: bool,
    /// Present when `IDAM_NEAR_PHASH_MAX_DISTANCE` is set and valid.
    pub near_phash_env_override: Option<u32>,
    pub effective_near_phash_max_distance: u32,
    /// Present when `IDAM_QUEUE_CONCURRENCY` is set and valid (#96)
    pub queue_concurrency_env_override: Option<u32>,
    pub effective_queue_concurrency: u32,
    /// Present when `IDAM_QUEUE_MAX_ATTEMPTS` is set and valid (#96)
    pub queue_max_attempts_env_override: Option<u32>,
    pub effective_queue_max_attempts: u32,
}

/// Optional secret wipe flags from the Settings UI (#97).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsSecretOpts {
    #[serde(default)]
    pub clear_stashdb_api_key: bool,
    #[serde(default)]
    pub clear_theporndb_api_token: bool,
}

#[tauri::command]
pub fn get_settings_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<SettingsResponse, String> {
    let settings = get_settings(&settings_store)?;
    let env_override = crate::phash::parse_env_near_phash_max_distance();
    let effective = settings.effective_near_phash_max_distance();
    let (public, has_stashdb_api_key, has_theporndb_api_token) =
        public_settings_snapshot(&settings);
    let queue_concurrency_env_override = parse_env_queue_concurrency();
    let queue_max_attempts_env_override = parse_env_queue_max_attempts();
    Ok(SettingsResponse {
        settings: public,
        has_stashdb_api_key,
        has_theporndb_api_token,
        error_reports_available: crate::error_report::is_available(),
        near_phash_env_override: env_override,
        effective_near_phash_max_distance: effective,
        queue_concurrency_env_override,
        effective_queue_concurrency: settings.effective_queue_concurrency(),
        queue_max_attempts_env_override,
        effective_queue_max_attempts: settings.effective_queue_max_attempts(),
    })
}

#[tauri::command]
pub async fn save_settings_command(
    settings: AppSettings,
    secret_opts: Option<SaveSettingsSecretOpts>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    watcher: State<'_, WatcherManager>,
    queue: State<'_, Arc<TaskQueue>>,
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let secret_opts = secret_opts.unwrap_or_default();
    let settings = save_settings_with_secret_opts(
        &settings_store,
        settings,
        secret_opts.clear_stashdb_api_key,
        secret_opts.clear_theporndb_api_token,
    )?;

    // #122: warn when theporndb_url is non-https outside loopback (never log tokens)
    if let Some(message) =
        crate::settings::theporndb_url_insecure_scheme_warning(&settings.theporndb_url)
    {
        persist_settings_warning(&db, message);
    }

    // Apply queue concurrency / max attempts immediately (#96)
    queue
        .apply_settings_options(&settings)
        .map_err(|e| format!("Failed to apply queue options: {e}"))?;

    // Running watcher picks up new scan directories; join off the async runtime
    if watcher.is_running() {
        let (paths, missing) = watcher::resolve_watch_paths(&settings.scan_directories);
        if !watcher.is_watching(&paths) {
            join_detached_worker(watcher.request_restart()).await?;
            if !paths.is_empty() {
                watcher
                    .start(paths, &missing, app, Arc::clone(&db), Arc::clone(&queue))
                    .map_err(|e| format!("Failed to reload watcher paths: {:#}", e))?;
            } else {
                let reason = watcher::missing_folders_message(&missing);
                watcher.set_problem(Some(format!("監控已停止：{reason}")));
            }
        }
    }

    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsReset {
    /// Where the broken file is now; `None` when it was already gone
    pub kept: Option<String>,
    /// Waiting jobs that would have moved videos by the default rules
    pub stopped_jobs: usize,
}

/// The user gives up on a settings file that cannot be read
#[tauri::command(async)]
pub fn reset_broken_settings_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<SettingsReset, String> {
    reset_broken_settings(&settings_store, &queue)
}

pub(crate) fn reset_broken_settings(
    settings_store: &Mutex<SettingsStore>,
    queue: &TaskQueue,
) -> Result<SettingsReset, String> {
    // Held to the end: workers waiting for it must find their jobs stopped
    let store = settings_store
        .lock()
        .map_err(|e| format!("Settings lock error: {}", e))?;
    if store.load().is_ok() {
        return Err("設定檔現在可以讀取，沒有重設".to_string());
    }
    let _holding = queue.hold_library()?;
    // In this order, so nothing moves when the app is closed in between
    let stopped = queue.stop_moves_before_reset()?;
    let kept = store.set_broken_file_aside().map_err(|e| {
        if let Err(undo) = queue.undo_stop(&stopped) {
            crate::app_log::warn(&format!("settings reset: jobs stay stopped: {undo}"));
        }
        format!("{e:#}")
    })?;
    Ok(SettingsReset {
        kept: kept.map(|path| path.to_string_lossy().into_owned()),
        stopped_jobs: stopped.count(),
    })
}

/// Write a settings problem to app_log + ErrorLog once (#122)
pub(crate) fn persist_settings_warning(db: &Arc<Mutex<Database>>, message: &str) {
    crate::app_log::warn(message);
    let Ok(guard) = db.lock() else {
        return;
    };
    match guard.has_error_log_entry(
        crate::settings::theporndb_url_warning_category,
        None,
        message,
    ) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!("commands: ErrorLog dedupe check failed: {e}");
            return;
        }
    }
    if let Err(e) = guard.insert_error_log_with_level(
        crate::settings::theporndb_url_warning_category,
        None,
        None,
        message,
        None,
        "warn",
    ) {
        eprintln!("commands: failed to write ErrorLog: {e}");
    }
}

/// Request to regenerate phash / cover / sprite without full scrape (#96)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegenerateAssetsRequest {
    /// When empty / omitted, use all library file ids
    #[serde(default)]
    pub file_ids: Vec<i64>,
    #[serde(default)]
    pub compute_phash: bool,
    #[serde(default)]
    pub generate_cover: bool,
    #[serde(default)]
    pub generate_sprite: bool,
    /// When true re-run even if asset already present; when false only fill missing
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegenerateAssetsResult {
    pub phash_attempted: usize,
    pub phash_written: usize,
    pub cover_attempted: usize,
    pub cover_written: usize,
    pub sprite_attempted: usize,
    pub sprite_written: usize,
}

/// Regenerate selected media assets for library files (missing-only or force) (#96)
pub async fn regenerate_assets(
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    settings: &AppSettings,
    request: RegenerateAssetsRequest,
    app: Option<&AppHandle>,
) -> Result<RegenerateAssetsResult, String> {
    if !request.compute_phash && !request.generate_cover && !request.generate_sprite {
        return Err("至少選擇一項要重跑的產生項目".to_string());
    }
    // Results are saved by the ids read here, however long that takes
    let _claim = claim_enqueue(db)?;

    let file_ids = if request.file_ids.is_empty() {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        guard
            .list_filtered_file_ids(&LibraryQuery::default())
            .map_err(|e| format!("Failed to list files: {}", e))?
    } else {
        request.file_ids.clone()
    };

    let mut result = RegenerateAssetsResult {
        phash_attempted: 0,
        phash_written: 0,
        cover_attempted: 0,
        cover_written: 0,
        sprite_attempted: 0,
        sprite_written: 0,
    };

    if request.compute_phash && !file_ids.is_empty() {
        let max_distance = settings.effective_near_phash_max_distance();
        let suppressions = queue.path_suppressions().ok();
        let jobs = {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            let mut jobs = Vec::new();
            for &file_id in &file_ids {
                let file = match guard.get_file_by_id(file_id) {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                let has_phash = file
                    .phash
                    .as_ref()
                    .map(|h| !h.trim().is_empty())
                    .unwrap_or(false);
                if has_phash && !request.force {
                    continue;
                }
                jobs.push(scanner::PhashJob {
                    file_id,
                    path: PathBuf::from(file.path),
                });
            }
            jobs
        };
        result.phash_attempted = jobs.len();
        if !jobs.is_empty() {
            let db_for_phash = Arc::clone(db);
            let suppressions_for_phash = suppressions.clone();
            let batch_size = scanner::phash_batch_size_from_env();
            let outcomes = tokio::task::spawn_blocking(move || {
                scanner::process_phash_jobs_in_batches(
                    &db_for_phash,
                    &jobs,
                    suppressions_for_phash.as_deref(),
                    max_distance,
                    batch_size,
                    |_| {},
                )
            })
            .await
            .map_err(|e| format!("Phash regenerate join failed: {e}"))?
            .map_err(|e| format!("Phash regenerate failed: {e}"))?;
            result.phash_written = outcomes
                .iter()
                .filter(|(_, o)| matches!(o, scanner::PhashApplyOutcome::Written))
                .count();
        }
    }

    if request.generate_cover && !file_ids.is_empty() {
        let db_for_cover = Arc::clone(db);
        let ids = file_ids.clone();
        let cover_dir = resolve_cover_output_dir(app);
        let force = request.force;
        let media_options = MediaGenOptions::from(settings);
        let outcomes = tokio::task::spawn_blocking(move || {
            scanner::ensure_scan_covers_with_force(
                &db_for_cover,
                &ids,
                &cover_dir,
                force,
                media_options,
            )
        })
        .await
        .map_err(|e| format!("Cover regenerate join failed: {e}"))?;
        result.cover_attempted = outcomes.len();
        result.cover_written = outcomes
            .iter()
            .filter(|(_, o)| matches!(o, scanner::ScanCoverOutcome::Written(_)))
            .count();
    }

    if request.generate_sprite && !file_ids.is_empty() {
        let db_for_sprite = Arc::clone(db);
        let ids = file_ids.clone();
        let sprite_dir = resolve_sprite_output_dir(app);
        let force = request.force;
        let media_options = MediaGenOptions::from(settings);
        let outcomes = tokio::task::spawn_blocking(move || {
            scanner::ensure_scan_sprites(
                &db_for_sprite,
                &ids,
                &sprite_dir,
                force,
                media_options,
            )
        })
        .await
        .map_err(|e| format!("Sprite regenerate join failed: {e}"))?;
        result.sprite_attempted = outcomes.len();
        result.sprite_written = outcomes
            .iter()
            .filter(|(_, o)| matches!(o, scanner::ScanSpriteOutcome::Written(_)))
            .count();
    }

    Ok(result)
}

#[tauri::command]
pub async fn regenerate_assets_command(
    request: RegenerateAssetsRequest,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    app: AppHandle,
) -> Result<RegenerateAssetsResult, String> {
    let settings = get_settings(&settings_store)?;
    regenerate_assets(&db, &queue, &settings, request, Some(&app)).await
}

fn backup_dir_from_store(settings_store: &Mutex<SettingsStore>) -> Result<PathBuf, String> {
    let store = settings_store
        .lock()
        .map_err(|e| format!("Settings lock error: {e}"))?;
    let settings = store
        .load()
        .map_err(|e| format!("Failed to load settings: {e}"))?;
    Ok(crate::db_backup::resolve_backup_dir(
        store.app_data_dir(),
        &settings.backup_dir,
    ))
}

fn backup_retention_from_store(settings_store: &Mutex<SettingsStore>) -> Result<u32, String> {
    let store = settings_store
        .lock()
        .map_err(|e| format!("Settings lock error: {e}"))?;
    let settings = store
        .load()
        .map_err(|e| format!("Failed to load settings: {e}"))?;
    Ok(settings.backup_retention_count.max(1))
}

/// Resolved backup directory (custom or app_data/backups)
#[tauri::command]
pub fn get_backup_dir_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<String, String> {
    backup_dir_from_store(&settings_store).map(|p| p.to_string_lossy().to_string())
}

/// List backup files in the configured backup directory
#[tauri::command(async)]
pub fn list_database_backups_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<Vec<crate::db_backup::BackupFileInfo>, String> {
    let dir = backup_dir_from_store(&settings_store)?;
    crate::db_backup::list_backups(&dir).map_err(|e| format!("{e:#}"))
}

/// Create a manual database backup now
#[tauri::command]
pub async fn create_database_backup_command(
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<crate::db_backup::BackupResult, String> {
    let dir = backup_dir_from_store(&settings_store)?;
    let retention = backup_retention_from_store(&settings_store)?;
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || crate::db_backup::create_backup(&db, &dir, retention, false))
        .await
        .map_err(|e| format!("create_database_backup join error: {e}"))?
        .map_err(|e| format!("{e:#}"))
}

/// Jobs know their files by id, which can mean another video in the restored library.
/// So waiting jobs are dropped with the library they belong to, and running ones must end first:
/// `patience` is how long to wait for them. A refused restore changes nothing.
pub fn restore_database_backup(
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    backup_path: &std::path::Path,
    dir: &std::path::Path,
    retention: u32,
    patience: std::time::Duration,
) -> Result<crate::db_backup::BackupResult, String> {
    let refused = |busy| crate::db_backup::restore_refused(busy).to_string();
    // Minutes later nobody may be looking at the page any more
    let gave_up = |message: String| {
        log_command_error(db, "restore", None, None, &message);
        message
    };
    let _paused = queue.pause()?.ok_or_else(|| refused(Work::Restore))?;
    let started = std::time::Instant::now();
    let mut checked = false;
    // Without the Restore claim: a running job may still need the claim of its file
    let restoring = loop {
        if let Some(busy) = moving::restore_blocker(db) {
            return Err(refused(busy));
        }
        let running = queue.running_job_count()?;
        if running == 0 {
            // A job that has just ended may still be writing that down
            match moving::try_claim(db, Work::Restore) {
                Ok(claim) => break claim,
                Err(busy @ (Work::File(_) | Work::TakeIn)) => {
                    if started.elapsed() >= patience {
                        return Err(gave_up(refused(busy)));
                    }
                }
                Err(busy) => return Err(refused(busy)),
            }
        } else if !checked {
            // Nobody should wait for a backup that cannot be used
            crate::db_backup::validate_backup_file(backup_path).map_err(|e| format!("{e:#}"))?;
            checked = true;
            continue;
        }
        if started.elapsed() >= patience {
            return Err(gave_up(format!(
                "還有 {running} 個背景工作正在執行，尚未還原備份，等待中的工作都還在。請等執行中的工作完成後再還原一次"
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    // The jobs stay as they are when the restore fails. The claim is kept until the queue
    // has let go of them, or what is queued meanwhile would be dropped with them
    let result =
        crate::db_backup::restore_while_claimed(&restoring, db, backup_path, dir, retention)
            .map_err(|e| format!("{e:#}"))?;
    match queue.follow_restored_database(db, "還原備份時取消") {
        Ok(0) => {}
        Ok(n) => {
            if let Ok(guard) = db.lock() {
                let message = format!("還原備份時取消了 {n} 個等待中的背景工作");
                let _ =
                    guard.insert_error_log_with_level("queue", None, None, &message, None, "warn");
            }
        }
        Err(e) => log_command_error(db, "queue", None, None, &format!("還原備份後整理工作佇列失敗：{e}")),
    }
    Ok(result)
}

/// Restore library database from a validated backup file
#[tauri::command]
pub async fn restore_database_backup_command(
    path: String,
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<crate::db_backup::BackupResult, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("請指定備份檔路徑".into());
    }
    let backup_path = PathBuf::from(crate::path_template::normalize_db_path(trimmed));
    let dir = backup_dir_from_store(&settings_store)?;
    let retention = backup_retention_from_store(&settings_store)?;
    let (db, queue) = (db.inner().clone(), queue.inner().clone());
    tokio::task::spawn_blocking(move || {
        let patience = std::time::Duration::from_secs(10 * 60);
        let result = restore_database_backup(&db, &queue, &backup_path, &dir, retention, patience);
        let message = match &result {
            Ok(pre) => {
                // The fingerprint jobs of the backup go on
                if let Err(e) = queue.resume_if_pending(app.clone(), Arc::clone(&db)) {
                    let message = format!("還原備份後啟動工作佇列失敗：{e}");
                    log_command_error(&db, "queue", None, None, &message);
                }
                format!("還原完成。還原前安全備份：{}。請確認資料庫狀態。", pre.file_name)
            }
            Err(e) => format!("還原失敗: {e}"),
        };
        crate::browser_links::notify_restore(&app, result.is_ok(), message);
        result
    })
    .await
    .map_err(|e| format!("restore_database_backup join error: {e}"))?
}

/// #74: read-only missing-file / orphan-cache report (zero writes)
#[tauri::command]
pub async fn check_missing_files_command(
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<crate::missing_reconcile::MissingReconcileReport, String> {
    let app_data_dir = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {e}"))?;
        store.app_data_dir().to_path_buf()
    };
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        crate::missing_reconcile::check_missing_files_locked(&db, &app_data_dir)
    })
    .await
    .map_err(|e| format!("check_missing_files join error: {e}"))?
    .map_err(|e| format!("{e:#}"))
}

/// #74: confirmed cleanup after check (personal-data rows never deleted)
#[tauri::command]
pub async fn cleanup_missing_files_command(
    options: crate::missing_reconcile::MissingCleanupOptions,
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<crate::missing_reconcile::MissingCleanupResult, String> {
    let app_data_dir = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {e}"))?;
        store.app_data_dir().to_path_buf()
    };
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        crate::missing_reconcile::cleanup_missing_files_locked(&db, &app_data_dir, &options)
    })
    .await
    .map_err(|e| format!("cleanup_missing_files join error: {e}"))?
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn start_watcher_command(
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    watcher: State<'_, WatcherManager>,
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<WatcherStatus, String> {
    let settings = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {}", e))?;
        store
            .load()
            .map_err(|e| format!("Failed to load settings: {}", e))?
    };

    let (paths, missing) = watcher::resolve_watch_paths(&settings.scan_directories);
    if paths.is_empty() {
        return Err(watcher::missing_folders_message(&missing));
    }

    // Stop prior session without blocking the async runtime on a long join
    join_detached_worker(watcher.request_restart()).await?;

    watcher
        .start(paths, &missing, app, Arc::clone(&db), Arc::clone(&queue))
        .map_err(|e| format!("Failed to start watcher: {:#}", e))
}

#[tauri::command]
pub async fn stop_watcher_command(
    watcher: State<'_, WatcherManager>,
) -> Result<WatcherStatus, String> {
    join_detached_worker(watcher.request_stop()).await?;
    Ok(watcher.status())
}

#[tauri::command(async)]
pub fn get_watcher_status_command(
    watcher: State<'_, WatcherManager>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<WatcherStatus, String> {
    watcher
        .status_with_waiting(&db)
        .map_err(|e| format!("{e:#}"))
}

/// What to do with the old videos in the watched folders
#[tauri::command(async)]
pub fn answer_waiting_videos_command(
    import: bool,
    watcher: State<'_, WatcherManager>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<WatcherStatus, String> {
    watcher
        .answer_waiting(&db, import)
        .and_then(|()| watcher.status_with_waiting(&db))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn get_task_queue_status_command(
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<TaskQueueStatus, String> {
    queue.status()
}

#[tauri::command(async)]
pub fn retry_task_command(
    job_id: u64,
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<u64, String> {
    // After a restart nothing may have started the workers yet
    ensure_queue_ready(&queue, Some(&app), &db)?;
    queue.retry(job_id)
}

async fn join_detached_worker(
    result: anyhow::Result<Option<std::thread::JoinHandle<()>>>,
) -> Result<(), String> {
    let handle = result.map_err(|e| format!("Failed to stop watcher: {:#}", e))?;
    if let Some(handle) = handle {
        tokio::task::spawn_blocking(move || {
            WatcherManager::join_worker(handle, std::time::Duration::from_secs(3));
        })
        .await
        .map_err(|e| format!("Watcher stop task join failed: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn scrape_file_command(
    file_id: i64,
    avdc_path: Option<String>,
    stashdb_url: Option<String>,
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<ScrapeResult, String> {
    // 優先使用設定檔中的路徑／URL；參數僅在非空時覆寫
    // State type MUST be Mutex<SettingsStore> (lib.rs manages Mutex::new(settings_store);
    // Arc<Mutex<...>> compiles but fails at runtime with state-not-managed).
    let mut persisted = get_settings(&settings_store)?;
    if let Some(path) = avdc_path.filter(|s| !s.trim().is_empty()) {
        persisted.avdc_path = path;
    }
    if let Some(url) = stashdb_url.filter(|s| !s.trim().is_empty()) {
        persisted.stashdb_url = url;
    }

    let _claim = claim_enqueue(&db)?;
    // 獲取檔案資訊並標為 processing（在 await 之前完成）
    let (file, on_disk) =
        pipeline::check_on_disk(&db, file_id).map_err(|e| format!("File not found: {e:#}"))?;
    if !on_disk {
        return Ok(ScrapeResult {
            success: false,
            metadata: None,
            tags: None,
            error: Some(format!("File missing on disk: {}", file.path)),
            filled_count: None,
            pending_count: None,
            change_batch_id: None,
            candidates: None,
            needs_choice: None,
        });
    }
    let (file_path, phash, known_source_ids) = {
        let db = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        db.update_file_status(file_id, file_status::processing)
            .map_err(|e| format!("Failed to mark processing: {}", e))?;
        let known = db
            .get_scrape_source_ids(file_id)
            .map_err(|e| format!("Failed to read source ids: {}", e))?
            .into_iter()
            .map(|row| (row.source, row.remote_id))
            .collect::<Vec<_>>();
        (
            PathBuf::from(&file.path),
            file.phash.clone(),
            known,
        )
    };

    // Explicit AVDC work dir under app data — do not rely on process cwd (#141 N-b)
    let avdc_dir = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {}", e))?;
        let dir = avdc_work_dir(store.app_data_dir());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("warn: failed to create avdc work dir {}: {e}", dir.display());
        }
        dir
    };

    // 執行刮削（不需要持有鎖）
    match scrape_metadata(
        &file_path,
        phash,
        &persisted,
        &known_source_ids,
        Some(avdc_dir.as_path()),
    )
    .await
    {
        Ok(ScrapeRunResult::Matched {
            metadata: scraped_meta,
            source_type,
        }) => {
            let source_remote = scraped_meta
                .source_key
                .as_deref()
                .zip(scraped_meta.remote_id.as_deref());
            let scrape_round_id = format!(
                "{}-{}",
                file_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let persisted_result = {
                let db = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                db.plan_and_persist_scrape_merge(crate::database::ScrapeMergePersistRequest {
                    file_id,
                    scraped: to_scrape_merge_input(&scraped_meta, source_type),
                    source_remote,
                    scrape_round_id: &scrape_round_id,
                    status: file_status::ready,
                })
                .map_err(|e| format!("Failed to persist scrape result: {}", e))?
            };

            Ok(ScrapeResult {
                success: true,
                metadata: Some(persisted_result.metadata),
                tags: Some(persisted_result.tags),
                error: None,
                filled_count: Some(persisted_result.filled_count),
                pending_count: Some(persisted_result.pending_count),
                change_batch_id: persisted_result.change_batch_id,
                candidates: None,
                needs_choice: None,
            })
        }
        Ok(ScrapeRunResult::NeedsChoice { source, candidates }) => {
            // Park multi-match for library pending filter; status ready like merge pending (#134)
            {
                let db = db
                    .lock()
                    .map_err(|e| format!("Database lock error: {}", e))?;
                db.park_scrape_choice_pending(file_id, &source, &candidates)
                    .map_err(|e| format!("Failed to persist scrape choice pending: {}", e))?;
            }
            Ok(ScrapeResult {
                success: false,
                metadata: None,
                tags: None,
                error: Some(format!("需要從 {} 的多筆刮削結果中選擇一筆", source)),
                filled_count: None,
                pending_count: None,
                change_batch_id: None,
                candidates: Some(candidates),
                needs_choice: Some(true),
            })
        }
        Err(e) => {
            // AVDC 與 StashDB／ThePornDB 皆失敗時的狀態見 settle_failed_scrape 錯誤不可吞掉
            // Never leak API keys into ErrorLog or UI error strings (#97)
            let secrets = settings_secrets(&persisted);
            let scrape_error = sanitize_error_message(&e.to_string(), &secrets);
            {
                let db = db.lock().map_err(|lock_err| {
                    format!(
                        "Scrape failed ({}); also failed to lock DB for scrape_failed: {}",
                        scrape_error, lock_err
                    )
                })?;
                pipeline::settle_failed_scrape(&db, file_id, &file.status, &e).map_err(
                    |status_err| {
                        format!(
                            "Scrape failed ({}); also failed to save the status: {}",
                            scrape_error, status_err
                        )
                    },
                )?;
                let _ = db.insert_error_log(
                    "scrape",
                    Some(file_id),
                    Some(&file_path.to_string_lossy()),
                    &scrape_error,
                    None,
                );
            }

            Ok(ScrapeResult {
                success: false,
                metadata: None,
                tags: None,
                error: Some(scrape_error),
                filled_count: None,
                pending_count: None,
                change_batch_id: None,
                candidates: None,
                needs_choice: None,
            })
        }
    }
}

/// Persist a user-chosen scrape candidate through ADR 0002 merge policy (#103).
#[tauri::command]
pub async fn apply_scrape_candidate_command(
    file_id: i64,
    candidate: ScrapeCandidate,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<ScrapeResult, String> {
    let scraped_meta = picked_to_scraped(candidate).map_err(|e| e.message)?;
    let source = scraped_meta.source_key.as_deref().unwrap_or_default();
    let source_type = format!("scraped_{source}");
    let source_remote = scraped_meta
        .source_key
        .as_deref()
        .zip(scraped_meta.remote_id.as_deref());
    let scrape_round_id = format!(
        "{}-pick-{}",
        file_id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let persisted_result = {
        let db = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        let _ = db
            .get_file_by_id(file_id)
            .map_err(|e| format!("File not found: {}", e))?;
        db.plan_and_persist_scrape_merge(crate::database::ScrapeMergePersistRequest {
            file_id,
            scraped: to_scrape_merge_input(&scraped_meta, source_type),
            source_remote,
            scrape_round_id: &scrape_round_id,
            status: file_status::ready,
        })
        .map_err(|e| format!("Failed to persist chosen scrape candidate: {}", e))?
    };
    Ok(ScrapeResult {
        success: true,
        metadata: Some(persisted_result.metadata),
        tags: Some(persisted_result.tags),
        error: None,
        filled_count: Some(persisted_result.filled_count),
        pending_count: Some(persisted_result.pending_count),
        change_batch_id: persisted_result.change_batch_id,
        candidates: None,
        needs_choice: None,
    })
}

#[tauri::command]
pub async fn update_file_metadata_command(
    _file_id: i64,
    metadata: Metadata,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.update_metadata_manual(&metadata)
        .map_err(|e| format!("Failed to update metadata: {}", e))
}

/// C1: unlock a merge field without changing its value (next scrape decides)
#[tauri::command]
pub async fn unlock_metadata_field_command(
    file_id: i64,
    field: String,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.unlock_metadata_field(file_id, &field)
        .map_err(|e| format!("Failed to unlock field: {}", e))
}

/// Mark a merge field as manually locked (origin=manual locked=1)
#[tauri::command]
pub async fn lock_metadata_field_command(
    file_id: i64,
    field: String,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.lock_metadata_field_manual(file_id, &field)
        .map_err(|e| format!("Failed to lock field: {}", e))
}

#[tauri::command]
pub async fn list_metadata_merge_pending_command(
    file_id: Option<i64>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<crate::database::MetadataMergePendingRow>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.list_metadata_merge_pending(file_id)
        .map_err(|e| format!("Failed to list merge pending: {}", e))
}

/// Resolve one pending merge field: keep | adopt (adopt refuses locked+nonempty)
#[tauri::command]
pub async fn resolve_metadata_merge_pending_command(
    file_id: i64,
    field: String,
    action: String,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Option<i64>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    db.resolve_metadata_merge_pending(file_id, &field, &action)
        .map_err(|e| format!("Failed to resolve merge pending: {}", e))
}

#[tauri::command]
pub async fn list_field_provenance_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<crate::database::FieldProvenanceRow>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    let map = db
        .get_field_provenance_map(file_id)
        .map_err(|e| format!("Failed to list field provenance: {}", e))?;
    let mut rows: Vec<_> = map
        .into_values()
        .map(|p| crate::database::FieldProvenanceRow {
            file_id: p.file_id,
            field: p.field,
            origin: p.origin,
            locked: p.locked,
            updated_at: p.updated_at,
        })
        .collect();
    rows.sort_by(|a, b| a.field.cmp(&b.field));
    Ok(rows)
}

/// The batch "undo this file's last batch" would take back, and how many files it touched
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoableMetadataBatch {
    pub id: i64,
    pub file_count: i64,
}

fn undoable_metadata_batch(
    db: &Database,
    file_id: i64,
) -> Result<Option<UndoableMetadataBatch>, String> {
    db.latest_undoable_metadata_change_batch_for_file(file_id)
        .and_then(|batch| {
            batch
                .map(|b| {
                    Ok(UndoableMetadataBatch {
                        id: b.id,
                        file_count: db.metadata_change_batch_file_count(b.id)?,
                    })
                })
                .transpose()
        })
        .map_err(|e| format!("Failed to load metadata change batch: {}", e))
}

/// `batch_id` is the one the user was shown; a newer one needs a new answer
fn undo_metadata_batch(db: &Database, file_id: i64, batch_id: i64) -> Result<(), String> {
    if undoable_metadata_batch(db, file_id)?.map(|b| b.id) != Some(batch_id) {
        return Err("變更紀錄已更新，請再按一次還原".into());
    }
    db.undo_metadata_change_batch(batch_id)
        .map_err(|e| format!("Failed to undo metadata change batch: {}", e))
}

#[tauri::command]
pub async fn get_undoable_metadata_batch_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Option<UndoableMetadataBatch>, String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    undoable_metadata_batch(&db, file_id)
}

#[tauri::command]
pub async fn undo_metadata_change_batch_for_file_command(
    file_id: i64,
    batch_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<(), String> {
    let db = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    undo_metadata_batch(&db, file_id, batch_id)
}

#[tauri::command]
pub async fn generate_preview_command(
    file_id: i64,
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<String, String> {
    let settings = get_settings(&settings_store)?;
    let sprite_dir = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {e}"))?;
        scanner::sprite_output_dir(store.app_data_dir())
    };
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let _claim = claim_enqueue(&db).map_err(anyhow::Error::msg)?;
        pipeline::generate_preview(&db, file_id, &settings, &sprite_dir)
    })
    .await
    .map_err(|e| format!("generate_preview join error: {e}"))?
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
pub fn check_ffmpeg_available_command() -> bool {
    ffmpeg::check_ffmpeg_available()
}

#[tauri::command]
pub async fn test_connectivity_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<ConnectivityReport, String> {
    let settings = {
        let store = settings_store
            .lock()
            .map_err(|e| format!("Settings lock error: {}", e))?;
        store
            .load()
            .map_err(|e| format!("Failed to load settings: {}", e))?
    };
    Ok(connectivity::check_all(&settings).await)
}

#[tauri::command(async)]
pub fn canonicalize_path_command(path: String) -> String {
    canonicalize_user_path(&path)
}

#[tauri::command(async)]
pub fn get_error_logs_command(
    limit: Option<i64>,
    level: Option<String>,
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<ErrorLogEntry>, String> {
    let trimmed = level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    match trimmed {
        Some(level) => get_error_logs_filtered(&db, limit, Some(level)),
        None => get_error_logs(&db, limit),
    }
}

#[tauri::command(async)]
pub fn clear_error_logs_command(db: State<'_, Arc<Mutex<Database>>>) -> Result<usize, String> {
    clear_error_logs(&db)
}

/// Enqueue pipeline jobs for selected files through the existing task queue
#[tauri::command(async)]
pub fn enqueue_pipeline_jobs_command(
    file_ids: Vec<i64>,
    options: Option<PipelineOptionsInput>,
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<EnqueueResult, String> {
    let base = options
        .unwrap_or(PipelineOptionsInput {
            enable_scrape: Some(true),
            enable_move: Some(true),
            enable_preview: Some(true),
        })
        .into_options();
    let settings = get_settings(&settings_store)?;
    enqueue_selected_files(Some(&app), &db, &queue, &settings, file_ids, base)
}

/// One-click organize: enqueue full pipeline for all non-missing library files
#[tauri::command(async)]
pub fn organize_eligible_files_command(
    app: AppHandle,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<EnqueueResult, String> {
    let settings = get_settings(&settings_store)?;
    organize_eligible_files(Some(&app), &db, &queue, &settings, batch_enqueue_limit())
}

/// Ids are looked up without the database lock in between, so a restore meanwhile would
/// let the rest name other videos. Any number of these may run together, like scans
fn claim_enqueue(db: &Arc<Mutex<Database>>) -> Result<moving::Claim, String> {
    moving::try_claim(db, Work::Scan)
        .map_err(|_| "正在還原備份，尚未排入工作。請等它完成後再試一次".to_string())
}

fn organize_eligible_files(
    app: Option<&AppHandle>,
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    settings: &AppSettings,
    limit: usize,
) -> Result<EnqueueResult, String> {
    let _enqueuing = claim_enqueue(db)?;
    let file_ids = {
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        guard
            .list_organizable_file_ids()
            .map_err(|e| format!("Failed to list files: {}", e))?
    };
    // #124 skip excluded paths for one-click organize
    let mut file_ids = crate::batch_organize::filter_organize_file_ids(db, settings, file_ids)
        .map_err(|e| format!("Failed to filter excluded paths: {e}"))?;
    // Some files stay eligible forever, so go on where the last click had no more room
    let last = queue.last_organized.load(Ordering::SeqCst);
    let start = file_ids.partition_point(|id| *id <= last);
    file_ids.rotate_left(start);

    let options = PipelineOptions {
        enable_scrape: settings.has_usable_source(),
        ..PipelineOptions::default()
    };
    let ids = file_ids.clone();
    let result =
        enqueue_files(app, db, queue, settings, ids, options, PickedBy::OneClick, limit)?;
    if let Some(left) = result.not_queued.first() {
        let done = file_ids.iter().take_while(|id| *id != left).last();
        queue.last_organized.store(*done.unwrap_or(&last), Ordering::SeqCst);
    }
    Ok(result)
}

/// Enqueue pipeline jobs for files the app picked itself. A failed scrape is not
/// repeated, or every one-click organize would ask the sources about all of them again.
///
/// Pass `app: None` to bind the DB without starting workers (integration tests).
pub fn enqueue_pipeline_jobs(
    app: Option<&AppHandle>,
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    settings: &AppSettings,
    file_ids: Vec<i64>,
    base: PipelineOptions,
) -> Result<EnqueueResult, String> {
    enqueue_files(app, db, queue, settings, file_ids, base, PickedBy::App, batch_enqueue_limit())
}

/// Enqueue pipeline jobs for files the user selected: a failed scrape is tried again
pub fn enqueue_selected_files(
    app: Option<&AppHandle>,
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    settings: &AppSettings,
    file_ids: Vec<i64>,
    base: PipelineOptions,
) -> Result<EnqueueResult, String> {
    enqueue_files(app, db, queue, settings, file_ids, base, PickedBy::User, batch_enqueue_limit())
}

#[allow(clippy::too_many_arguments)]
fn enqueue_files(
    app: Option<&AppHandle>,
    db: &Arc<Mutex<Database>>,
    queue: &Arc<TaskQueue>,
    settings: &AppSettings,
    file_ids: Vec<i64>,
    base: PipelineOptions,
    picked_by: PickedBy,
    limit: usize,
) -> Result<EnqueueResult, String> {
    if file_ids.is_empty() {
        return Ok(EnqueueResult {
            job_ids: Vec::new(),
            enqueued: 0,
            skipped: 0,
            not_queued: Vec::new(),
            notice: None,
        });
    }

    let _enqueuing = claim_enqueue(db)?;
    ensure_queue_ready(queue, app, db)?;

    if base.is_noop() {
        return Err("Pipeline options disable all steps".to_string());
    }

    let mut job_ids = Vec::new();
    let mut skipped = 0usize;
    let mut not_queued = Vec::new();
    let mut names = StudioNames::default();
    let mut lacks_details = false;

    for file_id in file_ids {
        if job_ids.len() >= limit {
            not_queued.push(file_id);
            continue;
        }

        let blocked = {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            guard
                .get_file_by_id(file_id)
                .map_or(true, |file| file_status::blocks_auto_pipeline(&file.status))
        };
        // Both ask the disk, which can take long, so neither holds the lock meanwhile
        if blocked || !pipeline::check_on_disk(db, file_id).is_ok_and(|(_, on_disk)| on_disk) {
            skipped += 1;
            continue;
        }
        let mut options = pipeline::options_without_lock(
            db,
            file_id,
            &base,
            settings,
            picked_by == PickedBy::User,
            &mut names,
        )
        .unwrap_or_else(|_| base.clone());
        // Without a source nothing will name it, and it would be queued for ever
        if picked_by == PickedBy::OneClick && !base.enable_scrape && options.enable_move {
            let meta = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?
                .get_metadata(file_id)
                .map_err(|e| format!("Failed to get metadata: {}", e))?;
            if pipeline::lacks_organize_metadata(meta.as_ref()) {
                options.enable_move = false;
                lacks_details = true;
            }
        }

        if options.is_noop() {
            skipped += 1;
            continue;
        }

        let options = match queue.steps_left(file_id, &options) {
            Ok(left) if left.is_noop() => {
                skipped += 1;
                continue;
            }
            Ok(left) => left,
            Err(e) => {
                log_command_error(
                    db,
                    "queue",
                    Some(file_id),
                    None,
                    &format!("active pipeline check failed: {}", e),
                );
                skipped += 1;
                continue;
            }
        };

        match queue.enqueue_pipeline(file_id, options, None) {
            Ok(id) => job_ids.push(id),
            Err(e) => {
                log_command_error(
                    db,
                    "queue",
                    Some(file_id),
                    None,
                    &format!("enqueue failed: {}", e),
                );
                skipped += 1;
            }
        }
    }

    Ok(EnqueueResult {
        enqueued: job_ids.len(),
        skipped,
        not_queued,
        job_ids,
        notice: lacks_details.then(|| format!("有影片還沒有資料，無法整理。{no_source_set_up}")),
    })
}

/// #73: read-only batch organize preview (no filesystem / path DB writes)
pub fn preview_batch_organize(
    db: &Arc<Mutex<Database>>,
    settings: &AppSettings,
    file_ids: Option<Vec<i64>>,
) -> Result<crate::batch_organize::OrganizePreviewResult, String> {
    crate::batch_organize::preview_batch_organize(db, settings, file_ids)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn preview_batch_organize_command(
    db: State<'_, Arc<Mutex<Database>>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    file_ids: Option<Vec<i64>>,
) -> Result<crate::batch_organize::OrganizePreviewResult, String> {
    let settings = get_settings(&settings_store)?;
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || preview_batch_organize(&db, &settings, file_ids))
        .await
        .map_err(|e| format!("preview_batch_organize join error: {e}"))?
}

/// #73: confirm previewed (file_id, dst_path) pairs and execute into schema v8 batch log
pub fn execute_batch_organize(
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    settings: &AppSettings,
    plans: Vec<crate::batch_organize::OrganizeExecutePlanItem>,
) -> Result<crate::batch_organize::OrganizeExecuteResult, String> {
    let suppressions = queue.path_suppressions()?;
    crate::batch_organize::execute_batch_organize(db, settings, plans, Some(&suppressions))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn execute_batch_organize_command(
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    plans: Vec<crate::batch_organize::OrganizeExecutePlanItem>,
) -> Result<crate::batch_organize::OrganizeExecuteResult, String> {
    let settings = get_settings(&settings_store)?;
    let (db, queue) = (db.inner().clone(), queue.inner().clone());
    tokio::task::spawn_blocking(move || execute_batch_organize(&db, &queue, &settings, plans))
        .await
        .map_err(|e| format!("execute_batch_organize join error: {e}"))?
}

/// #73: one-click undo of the latest batch that still has moved / undo_refused items
pub fn undo_last_organize_batch(
    db: &Arc<Mutex<Database>>,
    queue: &TaskQueue,
    batch_id: Option<i64>,
) -> Result<crate::batch_organize::OrganizeUndoResult, String> {
    let suppressions = queue.path_suppressions()?;
    crate::batch_organize::undo_organize_batch(db, batch_id, Some(&suppressions))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn undo_last_organize_batch_command(
    batch_id: Option<i64>,
    db: State<'_, Arc<Mutex<Database>>>,
    queue: State<'_, Arc<TaskQueue>>,
) -> Result<crate::batch_organize::OrganizeUndoResult, String> {
    let (db, queue) = (db.inner().clone(), queue.inner().clone());
    tokio::task::spawn_blocking(move || undo_last_organize_batch(&db, &queue, batch_id))
        .await
        .map_err(|e| format!("undo_last_organize_batch join error: {e}"))?
}

/// #73: latest undoable batch summary for UI enable/disable
pub fn get_last_undoable_organize_batch(
    db: &Arc<Mutex<Database>>,
) -> Result<Option<crate::database::OrganizeBatch>, String> {
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .latest_undoable_organize_batch()
        .map_err(|e| format!("Failed to load undoable batch: {}", e))
}

#[tauri::command]
pub async fn get_last_undoable_organize_batch_command(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Option<crate::database::OrganizeBatch>, String> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || get_last_undoable_organize_batch(&db))
        .await
        .map_err(|e| format!("get_last_undoable_organize_batch join error: {e}"))?
}

#[cfg(test)]
mod metadata_undo_tests {
    use super::{undo_metadata_batch, undoable_metadata_batch, UndoableMetadataBatch};
    use crate::database::{
        BatchEditFilesMetadataRequest, Database, StudioEditMode, StudioEditOp,
    };

    fn set_studio(db: &Database, file_ids: Vec<i64>, name: &str) -> i64 {
        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids,
            tags: None,
            actors: None,
            studio: Some(StudioEditOp {
                mode: StudioEditMode::Set,
                value: Some(name.into()),
            }),
        })
        .unwrap()
        .change_batch_id
        .unwrap()
    }

    #[test]
    fn undo_says_how_many_files_and_only_takes_back_the_batch_shown() {
        let db = Database::new(":memory:").unwrap();
        let a = db.insert_file("/videos/a.mp4", 1, None).unwrap();
        let b = db.insert_file("/videos/b.mp4", 1, None).unwrap();
        let studio = |id| db.get_metadata(id).unwrap().and_then(|m| m.studio);
        assert_eq!(undoable_metadata_batch(&db, a).unwrap(), None);

        let both = set_studio(&db, vec![a, b], "Both");
        let shown = undoable_metadata_batch(&db, a).unwrap();
        assert_eq!(shown, Some(UndoableMetadataBatch { id: both, file_count: 2 }));

        let only_a = set_studio(&db, vec![a], "OnlyA");
        assert!(undo_metadata_batch(&db, a, both).is_err());
        assert_eq!(studio(b).as_deref(), Some("Both"));
        let shown = undoable_metadata_batch(&db, a).unwrap();
        assert_eq!(shown, Some(UndoableMetadataBatch { id: only_a, file_count: 1 }));

        undo_metadata_batch(&db, a, only_a).unwrap();
        undo_metadata_batch(&db, a, both).unwrap();
        assert_eq!((studio(a), studio(b)), (None, None));
    }
}

#[cfg(test)]
mod json_name_tests {
    use super::{ResolvePathCollisionOutcome, ResolveSuspectedOutcome};
    use crate::database::Database;

    /// The names `src/types.ts` reads
    #[test]
    fn resolve_results_and_source_ids_use_the_names_the_ui_reads() {
        let db = Database::new(":memory:").unwrap();
        db.insert_file("/videos/a.mp4", 1, None).unwrap();
        let file = Box::new(db.get_files_with_metadata().unwrap().remove(0));
        let new_path = String::from("/videos/a-1.mp4");
        let cases = [
            (serde_json::to_value(&file), "sourceIds"),
            (
                serde_json::to_value(ResolveSuspectedOutcome::Confirmed { file_id: 1 }),
                "fileId",
            ),
            (
                serde_json::to_value(ResolveSuspectedOutcome::Ignored {
                    file: file.clone(),
                    pipeline_enqueued: true,
                }),
                "pipelineEnqueued",
            ),
            (
                serde_json::to_value(ResolvePathCollisionOutcome::Suffix {
                    file: file.clone(),
                    new_path: new_path.clone(),
                }),
                "newPath",
            ),
            (
                serde_json::to_value(ResolvePathCollisionOutcome::Overwrite {
                    file,
                    new_path,
                    kept_old_file: None,
                }),
                "keptOldFile",
            ),
        ];
        for (json, key) in cases {
            let json = json.unwrap();
            assert!(json.get(key).is_some(), "{key} missing in {json}");
        }
    }
}

#[cfg(test)]
mod managed_state_contract_tests {
    use super::get_settings;
    use crate::settings::SettingsStore;
    use std::any::TypeId;
    use std::sync::{Arc, Mutex};

    #[test]
    fn scrape_settings_state_matches_get_settings_mutex() {
        // scrape_file_command takes State<'_, Mutex<SettingsStore>> so it can
        // share get_settings(&Mutex<...>) with other commands. Arc<Mutex<...>>
        // would still call .lock() at compile time but fail Tauri state lookup.
        assert_eq!(
            TypeId::of::<Mutex<SettingsStore>>(),
            TypeId::of::<crate::ManagedSettingsStore>()
        );
        assert_ne!(
            TypeId::of::<Mutex<SettingsStore>>(),
            TypeId::of::<Arc<Mutex<SettingsStore>>>()
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Mutex::new(SettingsStore::new(dir.path()));
        let loaded = get_settings(&store).expect("load defaults");
        assert!(loaded.theporndb_url.contains("://") || !loaded.theporndb_url.is_empty());
    }
}

#[cfg(test)]
mod media_info_backfill_single_flight_tests {
    use super::{backfill_media_info, moving, MediaInfoBackfillRunGuard, Work};
    use crate::database::Database;
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;
    use std::time::Duration;

    #[test]
    fn concurrent_backfill_is_rejected_and_guard_releases_for_retry() {
        let db = Arc::new(Mutex::new(Database::new(":memory:").expect("db")));
        let barrier = Arc::new(Barrier::new(2));
        let barrier_hold = Arc::clone(&barrier);
        let holder = thread::spawn(move || {
            let _guard = MediaInfoBackfillRunGuard::try_acquire().expect("acquire first");
            barrier_hold.wait();
            // Hold until the concurrent attempt has failed
            thread::sleep(Duration::from_millis(50));
            barrier_hold.wait();
        });

        barrier.wait();
        let err = backfill_media_info(&db, Some(1), None).expect_err("second start");
        assert!(
            err.contains("already running"),
            "expected already-running error, got {err}"
        );
        barrier.wait();
        holder.join().expect("holder");

        let ok = backfill_media_info(&db, Some(1), None).expect("retry after release");
        assert!(!ok.cancelled);
        assert_eq!(ok.processed, 0);

        let restoring = moving::claim(&db, Work::Restore);
        let err = backfill_media_info(&db, Some(1), None).expect_err("restoring");
        assert!(err.contains("正在還原備份"), "{err}");
        drop(restoring);
        backfill_media_info(&db, Some(1), None).expect("restored");
        assert_eq!(moving::restore_blocker(&db), None);
    }
}

#[cfg(test)]
mod path_tests {
    use super::{
        canonicalize_user_path, execute_batch_organize, normalize_scan_directories,
        preview_batch_organize, save_settings, save_settings_with_secret_opts,
        undo_last_organize_batch, validate_organize_absolute_paths,
    };
    use crate::database::{Database, Metadata};
    use crate::settings::{public_settings_snapshot, AppSettings, SettingsStore};
    use crate::task_queue::TaskQueue;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn normalize_dedupes_canonical_paths() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("idam_canon_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&dir).unwrap();
        let canon = canonicalize_user_path(dir.to_str().unwrap());
        assert!(!canon.is_empty());
        let dirs = vec![
            dir.to_string_lossy().to_string(),
            canon.clone(),
            format!("{}/.", dir.display()),
        ];
        let normalized = normalize_scan_directories(&dirs);
        assert_eq!(normalized.len(), 1, "{:?}", normalized);
        assert_eq!(normalized[0], canon);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_organize_paths_rejects_relative() {
        // #126 S1
        let mut settings = AppSettings::default();
        settings.organize_output_root = "relative/root".to_string();
        settings.normalize_for_save();
        let err = validate_organize_absolute_paths(&settings).expect_err("relative root");
        assert!(err.contains("absolute"), "{err}");

        let mut settings = AppSettings::default();
        settings.organize_exclude_paths = vec!["relative/exclude".to_string()];
        settings.normalize_for_save();
        let err = validate_organize_absolute_paths(&settings).expect_err("relative exclude");
        assert!(err.contains("absolute"), "{err}");
    }

    #[test]
    fn save_settings_rejects_relative_organize_paths() {
        // #126 S1
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("idam_save_abs_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&dir).unwrap();
        let store = Mutex::new(SettingsStore::new(&dir));

        let mut settings = AppSettings::default();
        settings.organize_output_root = "not/absolute".to_string();
        let err = save_settings(&store, settings).expect_err("reject relative root");
        assert!(err.contains("absolute"), "{err}");

        let mut settings = AppSettings::default();
        settings.organize_output_root = dir.to_string_lossy().to_string();
        settings.organize_exclude_paths = vec!["also/relative".to_string()];
        let err = save_settings(&store, settings).expect_err("reject relative exclude");
        assert!(err.contains("absolute"), "{err}");

        let mut settings = AppSettings::default();
        settings.organize_output_root = dir.to_string_lossy().to_string();
        settings.organize_exclude_paths = vec![dir.join("games").to_string_lossy().to_string()];
        let saved = save_settings(&store, settings).expect("absolute ok");
        assert!(!saved.organize_output_root.is_empty());

        // #80: a broken number rule must not reach settings.json
        let mut settings = AppSettings::default();
        settings.number_rules = vec![crate::number_rules::NumberRule {
            pattern: "(".into(),
            format: String::new(),
        }];
        let err = save_settings(&store, settings).expect_err("reject broken rule");
        assert!(err.contains("第 1 條"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_settings_never_replaces_keys_it_could_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, [0xff, 0xfe]).unwrap();
        let store = Mutex::new(SettingsStore::new(dir.path()));
        let error = save_settings(&store, AppSettings::default()).unwrap_err();
        assert!(error.contains("settings.json"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe]);
    }

    /// The watcher would import, and maybe move, a file the app itself just moved
    #[test]
    fn batch_organize_and_undo_keep_the_watcher_away() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(dir.path().join("a.db").to_str().unwrap()).unwrap();
        let src = dir.path().join("one.mp4");
        fs::write(&src, b"one").unwrap();
        let file_id = db.insert_file(src.to_str().unwrap(), 3, None).unwrap();
        db.update_metadata(&Metadata {
            file_id,
            title: Some("One".to_string()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .unwrap();
        let db = Arc::new(Mutex::new(db));
        let queue = TaskQueue::with_concurrency(1);
        let settings = AppSettings {
            output_template: "lib/{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let preview = preview_batch_organize(&db, &settings, None).unwrap();
        let dst_path = preview.items[0].dst_path.clone();
        let plans = vec![crate::batch_organize::OrganizeExecutePlanItem {
            file_id,
            dst_path: dst_path.clone(),
        }];
        let suppressed = |path: &str| {
            let paths = queue.path_suppressions().unwrap();
            paths.is_suppressed(std::path::Path::new(path))
        };

        let done = execute_batch_organize(&db, &queue, &settings, plans).unwrap();
        assert_eq!(done.moved, 1);
        assert!(suppressed(&dst_path));
        assert!(!suppressed(src.to_str().unwrap()));
        assert_eq!(undo_last_organize_batch(&db, &queue, None).unwrap().undone, 1);
        assert!(suppressed(src.to_str().unwrap()));
    }

    #[test]
    fn save_settings_keeps_secrets_when_frontend_sends_empty() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "idam_save_secrets_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        let store = Mutex::new(SettingsStore::new(&dir));

        let mut seeded = AppSettings::default();
        seeded.stashdb_api_key = "seed-stash".to_string();
        seeded.theporndb_api_token = "seed-tpdb".to_string();
        save_settings(&store, seeded).expect("seed");

        let mut update = AppSettings::default();
        update.avdc_path = "/tmp/avdc.py".to_string();
        update.stashdb_api_key.clear();
        update.theporndb_api_token.clear();
        let saved = save_settings(&store, update).expect("keep secrets");
        assert_eq!(saved.stashdb_api_key, "seed-stash");
        assert_eq!(saved.theporndb_api_token, "seed-tpdb");

        let cleared = save_settings_with_secret_opts(&store, AppSettings::default(), true, true)
            .expect("clear secrets");
        assert!(cleared.stashdb_api_key.is_empty());
        assert!(cleared.theporndb_api_token.is_empty());

        let (public, has_stash, has_tpdb) = public_settings_snapshot(&cleared);
        assert!(!has_stash);
        assert!(!has_tpdb);
        assert!(public.stashdb_api_key.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod enqueue_tests {
    use super::*;
    use crate::file_open::disk_hook;

    struct Library {
        dir: PathBuf,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
    }

    impl Library {
        fn new() -> Self {
            Self {
                dir: crate::test_dir(),
                db: Arc::new(Mutex::new(Database::new(":memory:").expect("db"))),
                queue: Arc::new(TaskQueue::with_options(1, 3)),
            }
        }

        fn add(&self, name: &str) -> i64 {
            let path = self.dir.join(name);
            std::fs::write(&path, b"x").expect("write");
            let db = self.db.lock().unwrap();
            db.insert_file(path.to_str().unwrap(), 1, None).expect("insert")
        }
    }

    fn only(scrape: bool, enable_move: bool, preview: bool) -> PipelineOptions {
        PipelineOptions {
            enable_scrape: scrape,
            enable_move,
            enable_preview: preview,
        }
    }

    #[test]
    fn requests_past_the_limit_come_back_apart_from_the_skipped_ones() {
        let lib = Library::new();
        let mut ids: Vec<i64> = (0..max_batch_enqueue + 2)
            .map(|n| lib.add(&format!("{n}.mp4")))
            .collect();
        ids.insert(0, 999_999);
        let settings = AppSettings::default();
        let options = only(false, false, true);
        let done =
            enqueue_pipeline_jobs(None, &lib.db, &lib.queue, &settings, ids.clone(), options)
                .expect("enqueue");
        assert_eq!((done.enqueued, done.skipped), (max_batch_enqueue, 1));
        assert_eq!(done.not_queued, ids[ids.len() - 2..]);
    }

    /// The first enqueue is one-click organize, the second a selection of the user
    #[test]
    fn only_a_selection_scrapes_again_after_a_failed_scrape() {
        let lib = Library::new();
        let id = lib.add("failed.mp4");
        lib.db.lock().unwrap().mark_scrape_failed_clearing_choice(id).unwrap();
        let settings = AppSettings::default();
        let scrape = only(true, false, false);
        let automatic =
            enqueue_pipeline_jobs(None, &lib.db, &lib.queue, &settings, vec![id], scrape.clone())
                .unwrap();
        assert_eq!((automatic.enqueued, automatic.skipped), (0, 1));
        let selected =
            enqueue_selected_files(None, &lib.db, &lib.queue, &settings, vec![id], scrape.clone())
                .unwrap();
        assert_eq!((selected.enqueued, selected.skipped), (1, 0));
        let status = lib.db.lock().unwrap().get_file_by_id(id).unwrap().status;
        assert_eq!(status, file_status::scrape_failed, "kept until a scrape succeeds");

        // Something to choose from is not a failure
        let parked = lib.add("parked.mp4");
        lib.db.lock().unwrap().park_scrape_choice_pending(parked, "theporndb", &[]).unwrap();
        let choice =
            enqueue_selected_files(None, &lib.db, &lib.queue, &settings, vec![parked], scrape)
                .unwrap();
        assert_eq!(choice.enqueued, 0);
    }

    /// Every page waits for this lock, and a drive that is gone can take long to say so
    #[test]
    fn the_database_is_free_while_enqueue_asks_the_disk() {
        let lib = Library::new();
        let gone = lib.add("gone.mp4");
        std::fs::remove_file(lib.dir.join("gone.mp4")).unwrap();
        let ids = vec![lib.add("one.mp4"), gone, lib.add("two.mp4")];
        let settings = AppSettings {
            organize_output_root: lib.dir.join("out").to_string_lossy().into_owned(),
            organize_exclude_paths: vec![lib.dir.join("no").to_string_lossy().into_owned()],
            ..AppSettings::default()
        };
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let (count, seen) = (std::rc::Rc::clone(&asked), Arc::clone(&lib.db));
        let done = disk_hook::during(
            move || {
                assert!(seen.try_lock().is_ok(), "locked while asking the disk");
                count.set(count.get() + 1);
            },
            || {
                let options = only(false, true, false);
                enqueue_pipeline_jobs(None, &lib.db, &lib.queue, &settings, ids, options).unwrap()
            },
        );
        assert_eq!((done.enqueued, done.skipped), (2, 1));
        // Three looks for the videos, then for the two found the exclude rules, the video
        // and whether it is where it belongs
        assert_eq!(asked.get(), 9);
        let status = lib.db.lock().unwrap().get_file_by_id(gone).unwrap().status;
        assert_eq!(status, file_status::missing);
    }

    /// The main button on a new installation
    #[test]
    fn one_click_organize_says_that_no_source_is_set_up() {
        let lib = Library::new();
        for n in 0..4 {
            lib.add(&format!("{n}.mp4"));
        }
        let mut settings = AppSettings { scan_generate_sprite: false, ..AppSettings::default() };
        let click = |settings: &AppSettings| {
            organize_eligible_files(None, &lib.db, &lib.queue, settings, 2).unwrap()
        };
        for _ in 0..2 {
            let done = click(&settings);
            assert_eq!((done.enqueued, done.skipped, done.not_queued.len()), (0, 4, 0));
            assert!(done.notice.unwrap().contains(no_source_set_up));
        }
        settings.stashdb_api_key = "key".to_string();
        let done = click(&settings);
        assert_eq!((done.enqueued, done.notice), (2, None));
    }

    #[test]
    fn one_click_organize_gets_to_the_files_after_the_limit() {
        let mut settings = AppSettings { scan_generate_sprite: false, ..AppSettings::default() };
        for by_hand in [true, false] {
            let lib = Library::new();
            let files: Vec<i64> = (0..4).map(|n| lib.add(&format!("{n}.mp4"))).collect();
            // Sources that never have an answer, or none at all and the details typed in
            settings.stashdb_api_key = if by_hand { "" } else { "key" }.to_string();
            for id in files.iter().filter(|_| by_hand) {
                let details = Metadata {
                    file_id: *id,
                    title: Some(format!("Title {id}")),
                    studio: Some("Studio".to_string()),
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    sprite_sheet_path: None,
                    source_type: None,
                };
                lib.db.lock().unwrap().update_metadata(&details).unwrap();
            }
            // Gives the files it chose, whose jobs then end without changing anything
            let click = || {
                let done =
                    organize_eligible_files(None, &lib.db, &lib.queue, &settings, 2).unwrap();
                assert_eq!(done.notice, None);
                let jobs = lib.queue.status().unwrap().jobs;
                let chosen = |job: &u64| jobs.iter().find(|j| j.job_id == *job).unwrap().file_id;
                let chosen: Vec<i64> = done.job_ids.iter().map(chosen).collect();
                lib.queue.drain_for_test().unwrap();
                chosen
            };
            assert_eq!(click(), files[..2]);
            assert_eq!(click(), files[2..]);
            assert_eq!(click(), files[..2], "from the front again");
            if by_hand {
                let plans = preview_batch_organize(&lib.db, &settings, None)
                    .unwrap()
                    .items
                    .into_iter()
                    .map(|item| crate::batch_organize::OrganizeExecutePlanItem {
                        file_id: item.file_id,
                        dst_path: item.dst_path,
                    })
                    .collect();
                execute_batch_organize(&lib.db, &lib.queue, &settings, plans).unwrap();
                assert_eq!(click(), [0i64; 0], "there is nothing left to do");
            }
        }
    }

    #[test]
    fn the_database_is_free_while_one_click_organize_applies_the_exclude_folders() {
        let lib = Library::new();
        std::fs::create_dir_all(lib.dir.join("no")).unwrap();
        lib.add("one.mp4");
        lib.add("no/two.mp4");
        let settings = AppSettings {
            organize_exclude_paths: vec![lib.dir.join("no").to_string_lossy().into_owned()],
            ..AppSettings::default()
        };
        let seen = Arc::clone(&lib.db);
        let done = disk_hook::during(
            move || assert!(seen.try_lock().is_ok(), "locked while asking the disk"),
            || organize_eligible_files(None, &lib.db, &lib.queue, &settings, 9).unwrap(),
        );
        assert_eq!((done.enqueued, done.skipped), (1, 0));
    }

    /// The ids of the rest would name other videos in the restored library
    #[test]
    fn a_restore_and_enqueue_do_not_run_together() {
        let lib = Library::new();
        let ids = vec![lib.add("one.mp4"), lib.add("two.mp4")];
        let settings = AppSettings::default();
        let by_hand = || {
            let options = only(false, true, false);
            enqueue_selected_files(None, &lib.db, &lib.queue, &settings, ids.clone(), options)
        };
        let one_click = || organize_eligible_files(None, &lib.db, &lib.queue, &settings, 9);
        let both: [&dyn Fn() -> Result<EnqueueResult, String>; 2] = [&by_hand, &one_click];

        let restoring = moving::claim(&lib.db, Work::Restore);
        for enqueue in both {
            assert!(enqueue().unwrap_err().contains("正在還原備份"));
        }
        assert_eq!(lib.queue.status().unwrap().pending, 0);
        drop(restoring);

        for enqueue in both {
            let asked = std::rc::Rc::new(std::cell::Cell::new(0));
            let (count, db) = (std::rc::Rc::clone(&asked), Arc::clone(&lib.db));
            let look = move || {
                assert_eq!(moving::try_claim(&db, Work::Restore).err(), Some(Work::Scan));
                count.set(count.get() + 1);
            };
            disk_hook::during(look, || enqueue().unwrap());
            assert!(asked.get() > 0);
            assert_eq!(moving::restore_blocker(&lib.db), None, "released");
        }
    }
}

#[cfg(test)]
mod move_tests {
    use super::*;
    use crate::path_template::{copy_fault, paths_equal, primary_idam_bak_path};
    use std::fs;
    use std::path::Path;

    struct Collision {
        _dir: tempfile::TempDir,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
        id: i64,
        source: PathBuf,
        desired: PathBuf,
    }

    /// `drive/new.mp4` wants the place of `lib/old.mp4`
    fn collision() -> Collision {
        let dir = tempfile::tempdir_in(crate::test_dir()).unwrap();
        let source = dir.path().join("drive").join("new.mp4");
        let desired = dir.path().join("lib").join("old.mp4");
        for (path, bytes) in [(&source, b"new"), (&desired, b"old")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let db = Database::new(dir.path().join("t.db").to_str().unwrap()).unwrap();
        let id = db.insert_file(source.to_str().unwrap(), 3, None).unwrap();
        db.mark_path_collision_atomic(id, desired.to_str().unwrap(), None).unwrap();
        Collision {
            _dir: dir,
            db: Arc::new(Mutex::new(db)),
            queue: Arc::new(TaskQueue::with_concurrency(1)),
            id,
            source,
            desired,
        }
    }

    impl Collision {
        fn resolve(&self, action: &str) -> Result<ResolvePathCollisionOutcome, String> {
            self.resolve_with(action, action == "overwrite")
        }

        fn resolve_with(
            &self,
            action: &str,
            confirmed: bool,
        ) -> Result<ResolvePathCollisionOutcome, String> {
            resolve_path_collision(&self.db, &self.queue, self.id, action, confirmed, |_| Ok(()))
        }

        fn status(&self) -> String {
            self.db.lock().unwrap().get_file_by_id(self.id).unwrap().status
        }
    }

    #[test]
    fn a_collision_can_be_resolved_after_its_drive_was_offline() {
        for action in ["suffix", "skip", "overwrite"] {
            let c = collision();
            let drive = c.source.parent().unwrap();
            let away = drive.with_file_name("away");
            fs::rename(drive, &away).unwrap();
            c.db.lock().unwrap().update_file_status(c.id, file_status::missing).unwrap();
            c.resolve(action).expect_err("the file is not there");
            fs::rename(&away, drive).unwrap();
            c.db.lock().unwrap().update_file_status(c.id, file_status::ready).unwrap();

            c.resolve(action).unwrap_or_else(|e| panic!("{action}: {e}"));
            assert_eq!(c.status(), file_status::ready, "{action}");
            assert!(c.db.lock().unwrap().get_pending_path_collision(c.id).unwrap().is_none());
            c.resolve(action).expect_err("only once");
        }
    }

    #[test]
    fn a_file_being_moved_is_left_alone() {
        let c = collision();
        let moving = moving::claim(&c.db, Work::File(c.id));
        let err = c.resolve("overwrite").unwrap_err();
        assert!(err.contains("正在搬移"), "{err}");
        assert_eq!(fs::read(&c.desired).unwrap(), b"old");
        drop(moving);
        c.resolve("overwrite").unwrap();
        assert_eq!(fs::read(&c.desired).unwrap(), b"new");
    }

    /// The place of the old video is on a drive that goes away in the middle of an overwrite
    #[cfg(unix)]
    #[test]
    fn the_old_video_comes_back_when_its_drive_was_away_during_an_overwrite() {
        use copy_fault::When;
        for when in [When::BackedUp, When::HalfCopied, When::Copied] {
            for action in ["skip", "suffix", "overwrite"] {
                let c = collision();
                let lib = c.desired.parent().unwrap().to_path_buf();
                let (drive, away) = (lib.with_file_name("volume"), lib.with_file_name("away"));
                fs::rename(&lib, &drive).unwrap();
                std::os::unix::fs::symlink(&drive, &lib).unwrap();
                let (from, to) = (drive.clone(), away.clone());
                copy_fault::arm_copy_at(when, move || fs::rename(from, to).unwrap());

                let err = c.resolve("overwrite").unwrap_err();
                let bak = primary_idam_bak_path(&c.desired);
                assert!(err.contains(bak.to_str().unwrap()), "{when:?}: {err}");
                for button in ["skip", "suffix", "overwrite"] {
                    let err = c.resolve(button).unwrap_err();
                    assert!(err.contains("接回"), "{when:?} {button}: {err}");
                }
                // Nor may a batch or the queue forget it
                let other = c.source.with_file_name("other.mp4");
                pipeline::finalize_move(&c.db, c.id, &c.source, &other, None).unwrap_err();
                assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 0);
                assert_eq!(fs::read(&c.source).unwrap(), b"new");

                fs::rename(&away, &drive).unwrap();
                if action == "skip" {
                    // As after a restart
                    assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 1);
                    assert_eq!(fs::read(&c.desired).unwrap(), b"old");
                }
                c.resolve(action).unwrap_or_else(|e| panic!("{when:?} {action}: {e}"));
                let mut left: Vec<_> = fs::read_dir(&lib)
                    .unwrap()
                    .map(|e| fs::read(e.unwrap().path()).unwrap())
                    .collect();
                left.sort();
                // After "overwrite" the old one is the file for the recycle bin
                let expected: &[&[u8]] = if action == "skip" { &[b"old"] } else { &[b"new", b"old"] };
                assert_eq!(left, expected, "{when:?} {action}");
                let place: &[u8] = if action == "overwrite" { b"new" } else { b"old" };
                assert_eq!(fs::read(&c.desired).unwrap(), place, "{when:?} {action}");
            }
        }
    }

    /// Without a way out, the video would be blocked for good, and `idam organize` for all videos
    #[cfg(unix)]
    #[test]
    fn a_confirmed_skip_gives_up_an_old_video_that_never_comes_back() {
        for case in ["drive away", "folder deleted", "empty drive"] {
            let c = collision();
            let root = c.desired.parent().unwrap().with_file_name("volume");
            fs::create_dir_all(&root).unwrap();
            let folder = root.join("lib");
            fs::rename(c.desired.parent().unwrap(), &folder).unwrap();
            let desired = folder.join("old.mp4");
            {
                let guard = c.db.lock().unwrap();
                guard.mark_path_collision_atomic(c.id, desired.to_str().unwrap(), None).unwrap();
            }
            let (from, to) = (root.clone(), root.with_file_name("away"));
            // A drive that is away cannot get its folder back by itself
            copy_fault::arm_copy(move || {
                fs::rename(&from, &to).unwrap();
                fs::write(&from, b"").unwrap();
            });
            c.resolve("overwrite").unwrap_err();
            if case != "drive away" {
                fs::remove_file(&root).unwrap();
                fs::create_dir(&root).unwrap();
            }
            if case == "folder deleted" {
                fs::write(root.join("other.mp4"), b"x").unwrap();
            }

            let bak = primary_idam_bak_path(&desired);
            for confirmed in [("skip", false), ("suffix", true), ("overwrite", true)] {
                let err = c.resolve_with(confirmed.0, confirmed.1).unwrap_err();
                // The page looks for these words
                assert!(err.starts_with("上次覆蓋中斷"), "{case}: {err}");
                assert!(err.contains(bak.to_str().unwrap()), "{case}: {err}");
                assert!(err.contains("資料夾被刪掉"), "{case}: {err}");
                assert!(err.contains("-2、-3"), "{case}: {err}");
            }
            // A restart does not give up by itself
            assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 0);

            c.resolve_with("skip", true).unwrap_or_else(|e| panic!("{case}: {e}"));
            assert_eq!(c.status(), file_status::ready);
            assert_eq!(fs::read(&c.source).unwrap(), b"new");
            let guard = c.db.lock().unwrap();
            assert!(guard.list_pending_moves().unwrap().is_empty(), "{case}");
            let logs = guard.list_error_logs(5).unwrap();
            let named = logs.iter().find(|l| l.path.as_deref() == bak.to_str());
            let message = &named.unwrap_or_else(|| panic!("{logs:?}")).message;
            assert!(message.contains("-2、-3") && message.contains("確認內容"), "{message}");
        }
    }

    #[allow(non_upper_case_globals)]
    const long: std::time::Duration = std::time::Duration::from_secs(20);

    /// One job is running, another one waits
    fn restore_with_jobs(c: &Collision) -> (u64, PathBuf, PathBuf) {
        let dir = c.desired.with_file_name("backups");
        let backup = crate::db_backup::create_backup(&c.db, &dir, 5, false).unwrap();
        c.queue.bind_database(Arc::clone(&c.db)).unwrap();
        let add = || c.queue.enqueue_pipeline(c.id, PipelineOptions::default(), None).unwrap();
        let running = add();
        add();
        assert_eq!(c.queue.start_one_for_test(), Some(running));
        (running, PathBuf::from(backup.path), dir)
    }

    #[test]
    fn a_refused_restore_keeps_the_waiting_jobs() {
        let c = collision();
        let (running, backup, dir) = restore_with_jobs(&c);
        let restore = |patience| {
            let started = std::time::Instant::now();
            let refused =
                restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, patience).unwrap_err();
            assert!(started.elapsed() < long / 2, "{refused}");
            assert_eq!(c.queue.status().unwrap().pending, 1, "{refused}");
            refused
        };
        let scan = moving::claim(&c.db, Work::Scan);
        assert!(restore(long).contains("正在掃描"));
        drop(scan);
        let organizing = moving::claim(&c.db, Work::Organize);
        assert!(restore(long).contains("還原上一批"));
        drop(organizing);
        let restoring = moving::claim(&c.db, Work::Restore);
        assert!(c.queue.retry(running).unwrap_err().contains("正在還原備份"));
        let settings = c.desired.with_file_name("broken");
        fs::create_dir_all(&settings).unwrap();
        fs::write(settings.join("settings.json"), "{broken").unwrap();
        let store = Mutex::new(SettingsStore::new(&settings));
        assert!(reset_broken_settings(&store, &c.queue).unwrap_err().contains("正在還原備份"));
        assert!(settings.join("settings.json").exists());
        assert_eq!(c.queue.status().unwrap().pending, 1);
        drop(restoring);
        assert!(restore(std::time::Duration::ZERO).contains("1 個背景工作正在執行"));

        // A scan that starts while the restore waits
        let db = Arc::clone(&c.db);
        let scan = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            moving::claim(&db, Work::Scan)
        });
        assert!(restore(long).contains("正在掃描"));
        drop(scan.join().unwrap());

        // The queue goes on
        assert_eq!(c.queue.start_one_for_test(), None, "same video");
        c.queue.finish_for_test(running);
        assert!(c.queue.start_one_for_test().is_some());
    }

    #[test]
    fn a_restore_waits_for_the_running_job_only() {
        let c = collision();
        let (running, backup, dir) = restore_with_jobs(&c);
        let (db, queue) = (Arc::clone(&c.db), Arc::clone(&c.queue));
        let (backup2, dir2) = (backup.clone(), dir.clone());
        let id = c.id;
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            // The job reaches its move only now
            let moving = moving::try_claim(&db, Work::File(id)).map_err(|busy| format!("{busy:?}"));
            let second = restore_database_backup(&db, &queue, &backup2, &dir2, 5, long);
            std::thread::sleep(std::time::Duration::from_millis(300));
            let not_started = queue.start_one_for_test().is_none();
            drop(moving.unwrap());
            // Its end is still to be written down
            let ending = moving::try_claim(&db, Work::File(id));
            queue.finish_for_test(running);
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(ending.is_ok());
            (second.unwrap_err(), not_started)
        });
        restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, long).unwrap();
        let (second, not_started) = worker.join().unwrap();
        assert!(second.contains("已經在還原備份"), "{second}");
        assert!(not_started);
        assert_eq!(c.queue.status().unwrap().pending, 0);
        restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, long).unwrap();
    }

    /// Watching takes in one video after another, so a restore has to wait for a gap
    #[test]
    fn a_restore_waits_for_a_video_that_is_taken_in() {
        let c = collision();
        let dir = c.desired.with_file_name("backups");
        let backup = crate::db_backup::create_backup(&c.db, &dir, 5, false).unwrap();
        let backup = PathBuf::from(backup.path);
        let count = || c.db.lock().unwrap().count_files().unwrap();
        let before = count();

        let taking_in = moving::try_claim(&c.db, Work::TakeIn).unwrap();
        // A new session of watching does not wait for the old one, nor for other work
        for other in [Work::TakeIn, Work::Scan, Work::Organize, Work::File(c.id)] {
            assert!(moving::try_claim(&c.db, other).is_ok(), "{other:?}");
        }
        let none = std::time::Duration::ZERO;
        let err = restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, none).unwrap_err();
        assert!(err.contains("匯入"), "{err}");
        let logs = c.db.lock().unwrap().list_error_logs(5).unwrap();
        assert!(logs.iter().any(|l| l.category == "restore" && l.message == err), "{logs:?}");

        std::thread::scope(|threads| {
            let restore =
                || restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, long).unwrap();
            let restoring = threads.spawn(restore);
            std::thread::sleep(std::time::Duration::from_millis(400));
            assert!(!restoring.is_finished());
            c.db.lock().unwrap().insert_file("/videos/taken-in.mp4", 1, None).unwrap();
            assert_eq!(count(), before + 1);
            drop(taking_in);
            restoring.join().unwrap();
        });
        assert_eq!(count(), before, "it went into the library before the restore");
        assert!(moving::try_claim(&c.db, Work::Restore).is_ok(), "released");
    }

    /// It writes by the ids it read at the start
    #[test]
    fn a_restore_is_refused_while_assets_are_made_again() {
        let c = collision();
        let dir = c.desired.with_file_name("backups");
        let backup = crate::db_backup::create_backup(&c.db, &dir, 5, false).unwrap();
        let backup = PathBuf::from(backup.path);
        let restore = || restore_database_backup(&c.db, &c.queue, &backup, &dir, 5, long);
        let rerun = || {
            let request = RegenerateAssetsRequest {
                file_ids: vec![],
                compute_phash: true,
                generate_cover: false,
                generate_sprite: false,
                force: true,
            };
            let settings = AppSettings::default();
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(regenerate_assets(&c.db, &c.queue, &settings, request, None))
        };
        std::thread::scope(|threads| {
            // It cannot go on without the library
            let library = c.db.lock().unwrap();
            let running = threads.spawn(rerun);
            let started = std::time::Instant::now();
            while moving::restore_blocker(&c.db).is_none() {
                assert!(started.elapsed() < long, "no claim");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let err = restore().unwrap_err();
            assert!(err.contains("產生封面"), "{err}");
            for other in [Work::Scan, Work::TakeIn, Work::Organize, Work::File(c.id)] {
                assert!(moving::try_claim(&c.db, other).is_ok(), "{other:?}");
            }
            drop(library);
            assert_eq!(running.join().unwrap().unwrap().phash_attempted, 1);
        });
        restore().unwrap();

        let restoring = moving::claim(&c.db, Work::Restore);
        assert!(rerun().unwrap_err().contains("正在還原備份"));
        drop(restoring);
        let sql = |sql: &str| c.db.lock().unwrap().conn.execute_batch(sql).unwrap();
        sql("ALTER TABLE Files RENAME TO Gone");
        rerun().unwrap_err();
        sql("ALTER TABLE Gone RENAME TO Files");
        restore().unwrap();
    }

    /// Without its fingerprint job a new video would stay "processing"
    #[test]
    fn a_restore_keeps_the_fingerprint_jobs_of_the_backup() {
        let c = collision();
        let dir = c.desired.with_file_name("backups");
        c.queue.bind_database(Arc::clone(&c.db)).unwrap();
        let job = crate::scanner::PhashJob { file_id: c.id, path: c.source.clone() };
        let phash = c.queue.enqueue_phash(job, None).unwrap();
        let organize = c.queue.enqueue_pipeline(c.id, PipelineOptions::default(), None).unwrap();
        let backup = crate::db_backup::create_backup(&c.db, &dir, 5, false).unwrap();
        restore_database_backup(&c.db, &c.queue, Path::new(&backup.path), &dir, 5, long).unwrap();
        let status = |id: u64| c.db.lock().unwrap().get_job(id as i64).unwrap().status;
        assert_eq!((status(phash), status(organize)), ("queued".into(), "cancelled".into()));
        let restarted = TaskQueue::with_concurrency(1);
        restarted.bind_database(Arc::clone(&c.db)).unwrap();
        for queue in [&*c.queue, &restarted] {
            assert_eq!(queue.status().unwrap().pending, 1);
            assert_eq!(queue.start_one_for_test(), Some(phash));
        }
    }

    #[test]
    fn a_restore_drops_waiting_jobs_and_a_failed_one_keeps_them() {
        let c = collision();
        let dir = c.desired.with_file_name("backups");
        c.queue.bind_database(Arc::clone(&c.db)).unwrap();
        let preview = PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: true,
        };
        let add = || c.queue.enqueue_pipeline(c.id, preview.clone(), None).unwrap();
        add();
        // The backup has a waiting job too
        let backup = crate::db_backup::create_backup(&c.db, &dir, 5, false).unwrap();
        let kept = add();
        let broken = dir.join("broken.db");
        fs::write(&broken, b"not a database").unwrap();
        restore_database_backup(&c.db, &c.queue, &broken, &dir, 5, long).unwrap_err();
        assert_eq!(c.queue.status().unwrap().pending, 2);
        assert!(c.db.lock().unwrap().get_job(kept as i64).unwrap().status == "queued");

        restore_database_backup(&c.db, &c.queue, Path::new(&backup.path), &dir, 5, long).unwrap();
        assert_eq!(c.queue.status().unwrap().pending, 0);
        assert_eq!(c.queue.start_one_for_test(), None);
        // Nor after a restart
        let restarted = TaskQueue::with_concurrency(1);
        restarted.bind_database(Arc::clone(&c.db)).unwrap();
        assert_eq!(restarted.status().unwrap().pending, 0);
        // The queue goes on
        let next = add();
        assert_eq!(c.queue.start_one_for_test(), Some(next));
    }

    /// Video B, whose place is the same as that of A; returns its id and path
    fn rival(c: &Collision) -> (i64, PathBuf, AppSettings) {
        let path = c.source.with_file_name("b.mp4");
        fs::write(&path, b"video-B").unwrap();
        let guard = c.db.lock().unwrap();
        let id = guard.insert_file(path.to_str().unwrap(), 7, None).unwrap();
        let meta = crate::database::Metadata {
            file_id: id,
            title: Some("old".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        };
        guard.update_metadata(&meta).unwrap();
        let settings = AppSettings {
            output_template: "{{title}}.{{ext}}".into(),
            organize_output_root: c.desired.parent().unwrap().to_string_lossy().into(),
            ..AppSettings::default()
        };
        (id, path, settings)
    }

    /// B has arrived at the shared place, but the library does not know yet
    #[test]
    fn an_overwrite_waits_for_a_video_that_is_arriving() {
        let c = collision();
        fs::remove_file(&c.desired).unwrap();
        let (b, _, settings) = rival(&c);
        {
            let guard = c.db.lock().unwrap();
            for (id, rating, tag) in [(c.id, 2, "A"), (b, 5, "B")] {
                guard.set_file_rating(id, Some(rating)).unwrap();
                guard.add_folder_tags(id, &[tag.to_string()]).unwrap();
            }
        }
        let is_whole = |id: i64, bytes: &[u8], rating: i64, tag: &str| {
            let guard = c.db.lock().unwrap();
            let file = guard.get_file_by_id(id).unwrap();
            assert_eq!(fs::read(&file.path).unwrap(), bytes);
            assert_eq!(file.rating, Some(rating));
            let tags = guard.get_file_tags(id).unwrap();
            assert_eq!(tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), [tag]);
        };
        let (db, queue, id) = (Arc::clone(&c.db), Arc::clone(&c.queue), c.id);
        let (tell, told) = std::sync::mpsc::channel();
        copy_fault::arm_copy_at(copy_fault::When::Renamed, move || {
            let result = resolve_path_collision(&db, &queue, id, "overwrite", true, |_| Ok(()));
            tell.send(result.map(|_| ())).unwrap();
        });
        assert!(pipeline::step_move_for_test(&c.db, b, &settings).unwrap());
        let err = told.try_recv().unwrap().unwrap_err();
        assert!(err.contains("目的地的影片正在搬移"), "{err}");
        is_whole(c.id, b"new", 2, "A");
        is_whole(b, b"video-B", 5, "B");
        assert_eq!(c.status(), file_status::path_collision);

        // Now the user is told which video is there, and may replace it
        assert!(c.resolve("overwrite").unwrap_err().contains("再按一次"));
        c.resolve("overwrite").unwrap();
        is_whole(c.id, b"new", 2, "A");
        assert!(moving::try_claim(&c.db, Work::Restore).is_ok(), "released");
    }

    /// The queue wants to move the old video away in the middle of the overwrite
    #[test]
    fn a_video_being_replaced_is_not_moved() {
        let c = collision();
        let old = {
            let guard = c.db.lock().unwrap();
            let old = guard.insert_file(c.desired.to_str().unwrap(), 3, None).unwrap();
            guard.mark_path_collision_atomic(c.id, c.desired.to_str().unwrap(), Some(old)).unwrap();
            old
        };
        let settings = AppSettings {
            output_template: "moved/{{filename}}.{{ext}}".into(),
            organize_output_root: c.desired.parent().unwrap().to_string_lossy().into(),
            ..AppSettings::default()
        };
        let db = Arc::clone(&c.db);
        let (send_thread, thread) = std::sync::mpsc::channel();
        copy_fault::arm_copy_at(copy_fault::When::Renamed, move || {
            assert!(moving::try_claim(&db, Work::File(old)).is_err());
            let mover = std::thread::spawn(move || {
                pipeline::step_move_for_test(&db, old, &settings).map_err(|e| format!("{e:#}"))
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(!mover.is_finished());
            send_thread.send(mover).unwrap();
        });
        c.resolve("overwrite").unwrap();
        let moved = thread.try_recv().unwrap().join().unwrap();
        assert_ne!(moved, Ok(true));
        let path = c.db.lock().unwrap().get_file_by_id(c.id).unwrap().path;
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn what_an_old_move_left_behind_does_not_stop_an_overwrite() {
        let c = collision();
        let (b, b_path, _) = rival(&c);
        // Both the video there and another one
        {
            let guard = c.db.lock().unwrap();
            let place = c.desired.to_str().unwrap();
            let old = guard.insert_file(place, 3, None).unwrap();
            guard.mark_path_collision_atomic(c.id, place, Some(old)).unwrap();
            for id in [b, old] {
                guard.set_pending_move_to(id, place, None).unwrap();
            }
        }
        let moving = moving::claim(&c.db, Work::File(b));
        assert!(c.resolve("overwrite").unwrap_err().contains("目的地的影片正在搬移"));
        assert_eq!(fs::read(&c.desired).unwrap(), b"old");
        drop(moving);
        c.resolve("overwrite").unwrap();
        assert_eq!(fs::read(&c.desired).unwrap(), b"new");
        assert_eq!(fs::read(&b_path).unwrap(), b"video-B");
        assert!(moving::try_claim(&c.db, Work::Restore).is_ok(), "released");
    }

    /// The library refuses B, so B is copied back while A finishes
    #[test]
    fn an_overwrite_survives_a_rival_that_is_moved_back() {
        let c = collision();
        {
            let guard = c.db.lock().unwrap();
            let old = guard.insert_file(c.desired.to_str().unwrap(), 3, None).unwrap();
            guard.mark_path_collision_atomic(c.id, c.desired.to_str().unwrap(), Some(old)).unwrap();
        }
        let (b, b_path, settings) = rival(&c);
        let db = Arc::clone(&c.db);
        let (arrived, wait_arrived) = std::sync::mpsc::channel();
        let (go_on, wait_go_on) = std::sync::mpsc::channel::<()>();
        let (send_thread, thread) = std::sync::mpsc::channel();
        copy_fault::arm_copy(move || {
            let worker = std::thread::spawn(move || {
                // Its first move is to the shared place, the second one is back
                copy_fault::arm_copy(move || {
                    copy_fault::arm_copy(move || {
                        arrived.send(()).unwrap();
                        wait_go_on.recv_timeout(long).unwrap();
                    })
                });
                pipeline::step_move_for_test(&db, b, &settings).map_err(|e| format!("{e:#}"))
            });
            wait_arrived.recv_timeout(long).unwrap();
            send_thread.send(worker).unwrap();
        });
        let overwritten = c.resolve("overwrite");
        go_on.send(()).unwrap();
        thread.recv_timeout(long).unwrap().join().unwrap().expect_err("the place is taken");
        overwritten.expect_err("B was there");
        assert_eq!(fs::read(&c.source).unwrap(), b"new");
        assert_eq!(fs::read(&b_path).unwrap(), b"video-B");
        assert_eq!(fs::read(primary_idam_bak_path(&c.desired)).unwrap(), b"old");
    }

    /// Nobody in the library owned the place, so B stays there
    #[test]
    fn an_overwrite_does_not_replace_or_delete_a_rival_that_arrived() {
        for copy_fails in [false, true] {
            let c = collision();
            let (b, b_path, settings) = rival(&c);
            let (db, lib) = (Arc::clone(&c.db), c.desired.parent().unwrap().to_path_buf());
            copy_fault::arm_copy(move || {
                assert!(pipeline::step_move_for_test(&db, b, &settings).unwrap());
                for entry in fs::read_dir(lib).unwrap().flatten() {
                    if copy_fails && entry.file_name().to_string_lossy().starts_with(".idam-tmp") {
                        fs::remove_file(entry.path()).unwrap();
                    }
                }
            });
            let err = c.resolve("overwrite").unwrap_err();
            let bak = primary_idam_bak_path(&c.desired);
            assert!(err.contains(bak.to_str().unwrap()), "{err}");
            assert!(!b_path.exists());
            assert_eq!(fs::read(&c.desired).unwrap(), b"video-B");
            assert_eq!(fs::read(&c.source).unwrap(), b"new");
            assert_eq!(fs::read(&bak).unwrap(), b"old");
        }
    }

    /// The drive cannot be read when the source should go; `gone`: it was deleted anyway
    #[cfg(unix)]
    fn overwrite_with_unknown_result(c: &Collision, gone: bool) {
        use std::os::unix::fs::PermissionsExt;
        let drive = c.source.parent().unwrap().to_path_buf();
        let (source, offline) = (c.source.clone(), drive.clone());
        copy_fault::arm_copy(move || {
            if gone {
                fs::remove_file(source).unwrap();
            }
            fs::set_permissions(offline, fs::Permissions::from_mode(0o000)).unwrap();
        });
        let result = c.resolve("overwrite");
        fs::set_permissions(&drive, fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap_err();
        assert_eq!(fs::read(&c.desired).unwrap(), b"new");
        // This test has one drive only; between two, file ids do not compare
        let guard = c.db.lock().unwrap();
        guard.set_pending_move_to(c.id, c.desired.to_str().unwrap(), None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn skip_after_an_unknown_overwrite_puts_the_old_video_back() {
        for restart in [false, true] {
            let c = collision();
            overwrite_with_unknown_result(&c, false);
            if restart {
                assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 1);
            }
            c.resolve("skip").unwrap();
            assert_eq!(fs::read(&c.desired).unwrap(), b"old");
            assert_eq!(fs::read(&c.source).unwrap(), b"new");
            assert!(!primary_idam_bak_path(&c.desired).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_overwrite_does_not_touch_a_file_that_is_not_its_copy() {
        let c = collision();
        overwrite_with_unknown_result(&c, false);
        fs::write(&c.desired, b"xyz").unwrap();
        assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 1);
        assert_eq!(fs::read(&c.desired).unwrap(), b"xyz");
        let bak = primary_idam_bak_path(&c.desired);
        assert_eq!(fs::read(&bak).unwrap(), b"old");
        let logs = c.db.lock().unwrap().list_error_logs(5).unwrap();
        assert!(logs.iter().any(|l| l.detail.as_deref() == bak.to_str()), "{logs:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_overwrite_is_finished_even_when_it_was_marked_missing() {
        let c = collision();
        let old = {
            let guard = c.db.lock().unwrap();
            let old = guard.insert_file(c.desired.to_str().unwrap(), 3, None).unwrap();
            guard.mark_path_collision_atomic(c.id, c.desired.to_str().unwrap(), Some(old)).unwrap();
            old
        };
        overwrite_with_unknown_result(&c, true);
        c.db.lock().unwrap().update_file_status(c.id, file_status::missing).unwrap();
        assert_eq!(pipeline::recover_pending_moves(&c.db).unwrap(), 1);
        let guard = c.db.lock().unwrap();
        let file = guard.get_file_by_id(c.id).unwrap();
        assert_eq!(file.status, file_status::ready);
        assert!(paths_equal(Path::new(&file.path), &c.desired));
        assert_eq!(guard.get_file_by_id(old).unwrap().status, file_status::missing);
        assert!(guard.get_pending_path_collision(c.id).unwrap().is_none());
    }

    /// The drive went away while the source was deleted: the new file may be the only one left
    #[cfg(unix)]
    #[test]
    fn overwrite_keeps_both_files_when_the_source_cannot_be_checked() {
        use std::os::unix::fs::PermissionsExt;
        let c = collision();
        let drive = c.source.parent().unwrap().to_path_buf();
        let (gone, offline) = (c.source.clone(), drive.clone());
        copy_fault::arm_copy(move || {
            fs::remove_file(gone).unwrap();
            fs::set_permissions(offline, fs::Permissions::from_mode(0o000)).unwrap();
        });
        let result = c.resolve("overwrite");
        fs::set_permissions(&drive, fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        let bak = primary_idam_bak_path(&c.desired);
        assert!(err.contains(bak.to_str().unwrap()), "{err}");
        assert_eq!(fs::read(&c.desired).unwrap(), b"new");
        assert_eq!(fs::read(&bak).unwrap(), b"old");
        {
            let guard = c.db.lock().unwrap();
            assert!(guard.get_pending_move_to(c.id).unwrap().is_some());
            // This test has one drive only; between two, file ids do not compare
            guard.set_pending_move_to(c.id, c.desired.to_str().unwrap(), None).unwrap();
        }
        c.resolve("overwrite").expect("the next try finishes it");
        let path = c.db.lock().unwrap().get_file_by_id(c.id).unwrap().path;
        assert!(paths_equal(Path::new(&path), &c.desired));
        assert_eq!(fs::read(&bak).unwrap(), b"old");
    }
}
