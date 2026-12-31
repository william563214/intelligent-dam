//! Minimal public surface for command-layer integration tests.
//! Not a stable application API — prefer `#[tauri::command]` wrappers in production.
//! Gated behind the `test-support` cargo feature (enabled in CI test/clippy).

pub use crate::batch_organize::{
    OrganizeExecutePlanItem, OrganizeExecuteResult, OrganizePreviewItem, OrganizePreviewResult,
    OrganizeUndoResult,
};
pub use crate::commands::{
    add_file_tag, cancel_backfill_media_info, clear_error_logs, clear_file_tags,
    enqueue_pipeline_jobs, enqueue_selected_files, execute_batch_organize, get_all_files, get_error_logs,
    get_error_logs_filtered, get_file_detail, get_file_tags, get_folder_tree,
    get_last_undoable_organize_batch, get_or_create_tag, get_scrape_choice_pending, get_settings,
    insert_error_log, list_actor_categories, list_duplicate_tombstones, list_studio_categories,
    list_studios, list_tag_categories, list_tags, preview_batch_organize, preview_output_template,
    query_codec_distribution, query_library, query_library_pending_counts, regenerate_assets,
    remove_duplicate_tombstone, resolve_suspected_duplicate_with_enqueue,
    save_settings, scan_directory, scan_multiple_directories, set_file_rating,
    undo_last_organize_batch, EnqueueResult, PipelineOptionsInput, PreviewTemplateResult,
    RegenerateAssetsRequest, RegenerateAssetsResult, ResolvePathCollisionOutcome,
    ResolveSuspectedOutcome, ScanResult,
};
pub use crate::commands::resolve_path_collision as resolve_path_collision_with_trash;
pub use crate::error_report::configure_with as configure_error_reports;
pub use crate::folder_tree::{build_folder_tree, FolderTreeNode};

/// Deletes the replaced file: tests must not fill the real recycle bin
pub fn resolve_path_collision(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    queue: &std::sync::Arc<TaskQueue>,
    file_id: i64,
    action: &str,
    confirmed: bool,
) -> Result<ResolvePathCollisionOutcome, String> {
    resolve_path_collision_with_trash(db, queue, file_id, action, confirmed, |path| {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    })
}

/// Convenience wrapper without pipeline enqueue (integration tests).
pub fn resolve_suspected_duplicate(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    queue: &std::sync::Arc<TaskQueue>,
    file_id: i64,
    action: &str,
) -> Result<ResolveSuspectedOutcome, String> {
    resolve_suspected_duplicate_with_enqueue(db, queue, file_id, action, None, None, None)
}
pub use crate::database::{
    codec_bucket_none, codec_bucket_probe_failed, codec_bucket_unprobed, current_schema_user_version,
    path_collision_tx_fault, CategoryListItem, CategoryListQuery, CategorySortBy, CategorySortDir,
    CodecCount, CodecDistribution, Database, DuplicateTombstone, ErrorLogEntry, FileDetail,
    FileMediaInfoUpdate, FileWithMetadata, JobRow, LibraryPendingCounts, LibraryPendingKind,
    LibraryQuery, LibraryQueryResult, LibrarySortDir, LibrarySortField, Metadata, NewJobRow,
    OrganizeBatch, OrganizeBatchItem, PathTombstoneAction, ScrapeChoicePending, Tag,
};
pub use crate::db_backup::{
    create_backup, list_backups, restore_fault, restore_from_backup, validate_backup_file,
    BackupFileInfo, BackupResult,
};
pub use crate::missing_reconcile::{
    check_missing_files, cleanup_missing_files, MissingCleanupOptions, MissingCleanupResult,
    MissingReconcileReport,
};
pub use crate::missing_reconcile::test_hooks as missing_reconcile_test_hooks;
pub use crate::scanner::write_phashes;
pub use crate::settings::BackupSchedule;
pub use crate::file_stability::{stability_error_category, StabilityOptions, StableOutcome};
pub use crate::path_template::{
    is_same_file_identity, move_file_overwrite_via_copy, overwrite_fault, read_fs_file_id, FsFileId,
};
pub use crate::pipeline::{
    finalize_move_fault, heal_identity_override, recover_pending_move_for, recover_pending_moves,
    PipelineOptions,
};
pub use crate::scanner::{
    log_interrupted_phash_recovery_failure, recover_interrupted_phash_processing,
    MediaInfoBackfillResult,
};
pub use crate::settings::{AppSettings, SettingsStore};
pub use crate::task_queue::{max_terminal_jobs, JobKind, TaskQueue};
pub use crate::watcher::{WatcherManager, WatcherOptions, WatcherStatus};

/// Test helper: backfill without Tauri progress emit (#130 / #140)
pub fn backfill_media_info(
    db: &std::sync::Arc<std::sync::Mutex<Database>>,
    limit: Option<usize>,
) -> Result<MediaInfoBackfillResult, String> {
    crate::commands::backfill_media_info(db, limit, None)
}
