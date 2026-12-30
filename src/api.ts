import { invoke } from "@tauri-apps/api/core";
import type {
  AppSettings,
  RegenerateAssetsRequest,
  RegenerateAssetsResult,
  BackupFileInfo,
  BackupResult,
  MissingCleanupOptions,
  MissingCleanupResult,
  MissingReconcileReport,
  BatchEditFilesMetadataRequest,
  BatchEditFilesMetadataResult,
  CategoryListItem,
  CategoryListQuery,
  CodecDistribution,
  FolderTreeNode,
  ConnectivityReport,
  AiConnection,
  AiTagBatch,
  DiskState,
  DuplicateReport,
  DuplicateTombstone,
  EnqueueResult,
  ErrorLogEntry,
  FieldProvenance,
  FileDetail,
  FileWithMetadata,
  HealthReport,
  LibraryPendingCounts,
  LibraryQuery,
  LibraryQueryResult,
  MediaInfoBackfillResult,
  MetadataMergePending,
  ScrapeChoicePending,
  MetadataMergeResolveAction,
  NameKind,
  NameMerge,
  NameMergeUndo,
  OrganizeBatch,
  OrganizeExecutePlanItem,
  OrganizeExecuteResult,
  OrganizePreviewResult,
  OrganizeUndoResult,
  PipelineOptionsInput,
  Follow,
  FollowCandidate,
  FollowCheck,
  FollowSearch,
  NumberRule,
  NumberRuleTest,
  PreviewTemplateResult,
  Release,
  ReleaseStatus,
  ResolvePathCollisionOutcome,
  ResolveSuspectedOutcome,
  ScanResult,
  SmartList,
  ScrapeCandidate,
  ScrapeResult,
  SaveSettingsOptions,
  SettingsReset,
  SettingsResponse,
  Metadata,
  Tag,
  WatcherStatus,
  TaskQueueStatus,
  TasteProfile,
  WallItem,
  OnlineSubtitle,
  Subtitle,
  LinkNotice,
} from "./types";

export async function scanMultipleDirectories(paths: string[]): Promise<ScanResult> {
  return await invoke("scan_multiple_directories_command", { paths });
}

export async function getAllFiles(): Promise<FileWithMetadata[]> {
  return await invoke("get_all_files_command");
}

/** #99 filtered / sorted / paginated library query */
export async function queryLibrary(
  query: LibraryQuery = {}
): Promise<LibraryQueryResult> {
  return await invoke("query_library_command", { query });
}

export async function listSmartLists(): Promise<SmartList[]> {
  return await invoke("list_smart_lists_command");
}

export async function createSmartList(
  name: string,
  query: LibraryQuery
): Promise<SmartList> {
  return await invoke("create_smart_list_command", { name, query });
}

/** Omitted fields keep their current value */
export async function updateSmartList(
  id: number,
  patch: { name?: string; query?: LibraryQuery }
): Promise<SmartList> {
  return await invoke("update_smart_list_command", {
    id,
    name: patch.name ?? null,
    query: patch.query ?? null,
  });
}

export async function deleteSmartList(id: number): Promise<boolean> {
  return await invoke("delete_smart_list_command", { id });
}

/** Exact effect of mergeNames without writing anything */
export async function previewNameMerge(
  kind: NameKind,
  names: string[],
  canonical: string
): Promise<NameMerge> {
  return await invoke("preview_name_merge_command", { kind, names, canonical });
}

export async function mergeNames(
  kind: NameKind,
  names: string[],
  canonical: string
): Promise<NameMerge> {
  return await invoke("merge_names_command", { kind, names, canonical });
}

export async function lastNameMerge(kind: NameKind): Promise<NameMerge | null> {
  return await invoke("last_name_merge_command", { kind });
}

export async function undoNameMerge(
  kind: NameKind,
  id: number
): Promise<NameMergeUndo> {
  return await invoke("undo_name_merge_command", { kind, id });
}

/** #110 all matching file ids for current filters (ignores pagination) */
export async function listFilteredFileIds(
  query: LibraryQuery = {}
): Promise<number[]> {
  return await invoke("list_filtered_file_ids_command", { query });
}

/** #110 batch edit tags / actors / studio in one transaction */
export async function batchEditFilesMetadata(
  request: BatchEditFilesMetadataRequest
): Promise<BatchEditFilesMetadataResult> {
  return await invoke("batch_edit_files_metadata_command", { request });
}

/** #134 pending-attention counts for library filter chips */
export async function queryLibraryPendingCounts(
  query: LibraryQuery = {}
): Promise<LibraryPendingCounts> {
  return await invoke("query_library_pending_counts_command", { query });
}

/** #134 load parked ThePornDB multi-match for a file */
export async function getScrapeChoicePending(
  fileId: number
): Promise<ScrapeChoicePending | null> {
  return await invoke("get_scrape_choice_pending_command", { fileId });
}

/** #130 / #140 backfill ffprobe media fields for rows still missing them */
export async function backfillMediaInfo(
  limit?: number | null
): Promise<MediaInfoBackfillResult> {
  return await invoke("backfill_media_info_command", {
    limit: limit ?? null,
  });
}

/** #140 N5 cancel an in-flight media-info backfill */
export async function cancelBackfillMediaInfo(): Promise<void> {
  return await invoke("cancel_backfill_media_info_command");
}

/** #130 aggregate video / audio codec and container counts */
export async function queryCodecDistribution(): Promise<CodecDistribution> {
  return await invoke("query_codec_distribution_command");
}

/** #132 single-file detail page */
export async function getFileDetail(
  fileId: number
): Promise<FileDetail | null> {
  return await invoke("get_file_detail_command", { fileId });
}

/** #133 open library file with OS default player (Rust validates path) */
export async function openWithDefaultPlayer(fileId: number): Promise<void> {
  return await invoke("open_with_default_player_command", { fileId });
}

/** #133 reveal library file in system file explorer (Rust validates path) */
export async function revealInExplorer(fileId: number): Promise<void> {
  return await invoke("reveal_in_explorer_command", { fileId });
}

/** #109 set or clear 1..=5 star rating (`null` clears) */
export async function setFileRating(
  fileId: number,
  rating: number | null
): Promise<void> {
  return await invoke("set_file_rating_command", { fileId, rating });
}

/** #99 / #101 foundation: list tags for filter toolbar */
export async function listTags(category?: string | null): Promise<Tag[]> {
  return await invoke("list_tags_command", {
    category: category ?? null,
  });
}

/** #99 / #101 foundation: distinct studios */
export async function listStudios(): Promise<string[]> {
  return await invoke("list_studios_command");
}

/** #101 tag category list with file counts */
export async function listTagCategories(
  query?: CategoryListQuery | null
): Promise<CategoryListItem[]> {
  return await invoke("list_tag_categories_command", {
    query: query ?? null,
  });
}

/** #101 actor category list with file counts */
export async function listActorCategories(
  query?: CategoryListQuery | null
): Promise<CategoryListItem[]> {
  return await invoke("list_actor_categories_command", {
    query: query ?? null,
  });
}

/** #101 studio category list with file counts */
export async function listStudioCategories(
  query?: CategoryListQuery | null
): Promise<CategoryListItem[]> {
  return await invoke("list_studio_categories_command", {
    query: query ?? null,
  });
}

/** #100 folder tree from indexed paths + scan roots */
export async function getFolderTree(): Promise<FolderTreeNode[]> {
  return await invoke("get_folder_tree_command");
}

/** Confirm or ignore a near-phash suspected duplicate. */
export async function resolveSuspectedDuplicate(
  fileId: number,
  action: "confirm" | "ignore"
): Promise<ResolveSuspectedOutcome> {
  return await invoke("resolve_suspected_duplicate_command", { fileId, action });
}

/** Preview Handlebars output_template with sample metadata (#40). */
export async function previewOutputTemplate(
  template: string,
  baseDir?: string
): Promise<PreviewTemplateResult> {
  return await invoke("preview_output_template_command", { template, baseDir });
}

/** Validate number rules and try them on a file name (#80). */
export async function testNumberRules(
  rules: NumberRule[],
  fileName: string
): Promise<NumberRuleTest> {
  return await invoke("test_number_rules_command", { rules, fileName });
}

/** Resolve a template destination collision: suffix / skip / overwrite. */
export async function resolvePathCollision(
  fileId: number,
  action: "suffix" | "skip" | "overwrite",
  confirmed = false
): Promise<ResolvePathCollisionOutcome> {
  return await invoke("resolve_path_collision_command", {
    fileId,
    action,
    confirmed,
  });
}

/** Changes only when the AI interface wrote to the library */
export async function getLibraryDataVersion(): Promise<number> {
  return await invoke("library_data_version_command");
}

export async function getAiConnection(): Promise<AiConnection> {
  return await invoke("ai_connection_command");
}

export async function listAiTagBatches(): Promise<AiTagBatch[]> {
  return await invoke("list_ai_tag_batches_command");
}

/** Returns how many tags were removed */
export async function undoAiTagBatch(batchId: number): Promise<number> {
  return await invoke("undo_ai_tag_batch_command", { batchId });
}

/** Every file of the query grouped by release (#83) */
export async function getPlayWall(query: LibraryQuery): Promise<WallItem[]> {
  return await invoke("play_wall_command", { query });
}

/** Lets the page read this one video; returns its path */
export async function preparePlayback(fileId: number): Promise<string> {
  return await invoke("prepare_playback_command", { fileId });
}

export async function recordPlay(fileId: number): Promise<void> {
  await invoke("record_play_command", { fileId });
}

/** Results of browser links not shown yet; each is returned once (#86) */
export async function takeLinkNotices(): Promise<LinkNotice[]> {
  return await invoke("take_link_notices_command");
}

/** Names of the subtitle files named after this video, best match first (#84) */
export async function listSubtitles(fileId: number): Promise<string[]> {
  return await invoke("list_subtitles_command", { fileId });
}

export async function loadSubtitle(
  fileId: number,
  name: string
): Promise<Subtitle> {
  return await invoke("load_subtitle_command", { fileId, name });
}

/** Opens a file dialog; null when it was cancelled */
export async function chooseSubtitle(fileId: number): Promise<Subtitle | null> {
  return await invoke("choose_subtitle_command", { fileId });
}

export async function findOnlineSubtitles(
  fileId: number
): Promise<OnlineSubtitle[]> {
  return await invoke("find_online_subtitles_command", { fileId });
}

/** Saves the Chinese file next to the video and returns its name */
export async function downloadOnlineSubtitle(
  fileId: number,
  page: string
): Promise<string> {
  return await invoke("download_online_subtitle_command", { fileId, page });
}

/** Computed locally from ratings and plays (#79) */
export async function getTasteProfile(): Promise<TasteProfile> {
  return await invoke("taste_profile_command");
}

export async function getHealthReport(): Promise<HealthReport> {
  return await invoke("health_report_command");
}

export async function getDuplicateReport(): Promise<DuplicateReport> {
  return await invoke("duplicate_report_command");
}

/** Keep one file, merge the other's data into it, move the other to the recycle bin */
export async function reclaimDuplicate(
  keepId: number,
  keepSeen: DiskState,
  removeId: number,
  removeSeen: DiskState
): Promise<void> {
  await invoke("reclaim_duplicate_command", {
    keepId,
    keepSeen,
    removeId,
    removeSeen,
  });
}

/** Recycle a file that already left the library as a duplicate */
export async function reclaimLeftover(
  tombstoneId: number,
  seen: DiskState
): Promise<void> {
  await invoke("reclaim_leftover_command", { tombstoneId, seen });
}

export async function listDuplicateTombstones(): Promise<DuplicateTombstone[]> {
  return await invoke("list_duplicate_tombstones_command");
}

export async function removeDuplicateTombstone(id: number): Promise<boolean> {
  return await invoke("remove_duplicate_tombstone_command", { id });
}

export async function scrapeFile(
  fileId: number,
  avdcPath?: string,
  stashdbUrl?: string
): Promise<ScrapeResult> {
  return await invoke("scrape_file_command", {
    fileId,
    avdcPath,
    stashdbUrl,
  });
}

export async function applyScrapeCandidate(
  fileId: number,
  candidate: ScrapeCandidate
): Promise<ScrapeResult> {
  return await invoke("apply_scrape_candidate_command", {
    fileId,
    candidate,
  });
}

export async function updateFileMetadata(
  fileId: number,
  metadata: Metadata
): Promise<void> {
  return await invoke("update_file_metadata_command", { fileId, metadata });
}

export async function listMetadataMergePending(
  fileId?: number | null
): Promise<MetadataMergePending[]> {
  return await invoke("list_metadata_merge_pending_command", {
    fileId: fileId ?? null,
  });
}

export async function resolveMetadataMergePending(
  fileId: number,
  field: string,
  action: MetadataMergeResolveAction
): Promise<number | null> {
  return await invoke("resolve_metadata_merge_pending_command", {
    fileId,
    field,
    action,
  });
}

export async function unlockMetadataField(
  fileId: number,
  field: string
): Promise<void> {
  return await invoke("unlock_metadata_field_command", { fileId, field });
}

export async function lockMetadataField(
  fileId: number,
  field: string
): Promise<void> {
  return await invoke("lock_metadata_field_command", { fileId, field });
}

export async function listFieldProvenance(
  fileId: number
): Promise<FieldProvenance[]> {
  return await invoke("list_field_provenance_command", { fileId });
}

/** The batch an undo would take back, or null */
export async function getUndoableMetadataBatch(
  fileId: number
): Promise<{ id: number; fileCount: number } | null> {
  return await invoke("get_undoable_metadata_batch_command", { fileId });
}

export async function undoMetadataChangeBatchForFile(
  fileId: number,
  batchId: number
): Promise<void> {
  return await invoke("undo_metadata_change_batch_for_file_command", {
    fileId,
    batchId,
  });
}

export async function generatePreview(fileId: number): Promise<string> {
  return await invoke("generate_preview_command", { fileId });
}

export async function checkFFmpegAvailable(): Promise<boolean> {
  return await invoke("check_ffmpeg_available_command");
}

export async function getSettings(): Promise<SettingsResponse> {
  return await invoke("get_settings_command");
}

/** Keep a settings file that cannot be read under another name and stop waiting moves */
export async function resetBrokenSettings(): Promise<SettingsReset> {
  return await invoke("reset_broken_settings_command");
}

export async function saveSettings(
  settings: AppSettings,
  options?: SaveSettingsOptions
): Promise<void> {
  return await invoke("save_settings_command", {
    settings,
    secretOpts: {
      clearStashdbApiKey: options?.clearStashdbApiKey ?? false,
      clearTheporndbApiToken: options?.clearTheporndbApiToken ?? false,
    },
  });
}

/** #96 regenerate phash / cover / sprite without full scrape */
export async function regenerateAssets(
  request: RegenerateAssetsRequest
): Promise<RegenerateAssetsResult> {
  return await invoke("regenerate_assets_command", { request });
}

export async function startWatcher(): Promise<WatcherStatus> {
  return await invoke("start_watcher_command");
}

export async function stopWatcher(): Promise<WatcherStatus> {
  return await invoke("stop_watcher_command");
}

export async function getWatcherStatus(): Promise<WatcherStatus> {
  return await invoke("get_watcher_status_command");
}

/** Take the old videos that wait into the library, or leave them alone */
export async function answerWaitingVideos(
  importThem: boolean
): Promise<WatcherStatus> {
  return await invoke("answer_waiting_videos_command", { import: importThem });
}

export async function getTaskQueueStatus(): Promise<TaskQueueStatus> {
  return await invoke("get_task_queue_status_command");
}

export async function retryTask(jobId: number): Promise<number> {
  return await invoke("retry_task_command", { jobId });
}

export async function testConnectivity(): Promise<ConnectivityReport> {
  return await invoke("test_connectivity_command");
}

export async function getErrorLogs(
  limit?: number,
  level?: string | null
): Promise<ErrorLogEntry[]> {
  return await invoke("get_error_logs_command", {
    limit,
    level: level || null,
  });
}

export async function clearErrorLogs(): Promise<number> {
  return await invoke("clear_error_logs_command");
}

export async function enqueuePipelineJobs(
  fileIds: number[],
  options?: PipelineOptionsInput
): Promise<EnqueueResult> {
  return await invoke("enqueue_pipeline_jobs_command", { fileIds, options });
}

export async function organizeEligibleFiles(): Promise<EnqueueResult> {
  return await invoke("organize_eligible_files_command");
}

/** #73: read-only batch organize preview */
export async function previewBatchOrganize(
  fileIds?: number[]
): Promise<OrganizePreviewResult> {
  return await invoke("preview_batch_organize_command", {
    fileIds: fileIds && fileIds.length > 0 ? fileIds : null,
  });
}

/** #73: confirm and execute batch moves from previewed (fileId, dstPath) pairs */
export async function executeBatchOrganize(
  plans: OrganizeExecutePlanItem[]
): Promise<OrganizeExecuteResult> {
  return await invoke("execute_batch_organize_command", { plans });
}

/** #73: undo last organize batch; refused when it is no longer `batchId` */
export async function undoLastOrganizeBatch(
  batchId?: number
): Promise<OrganizeUndoResult> {
  return await invoke("undo_last_organize_batch_command", { batchId });
}

/** #73: latest undoable batch (or null) */
export async function getLastUndoableOrganizeBatch(): Promise<OrganizeBatch | null> {
  return await invoke("get_last_undoable_organize_batch_command");
}

export async function canonicalizePath(path: string): Promise<string> {
  return await invoke("canonicalize_path_command", { path });
}

/** #111: resolved backup directory path */
export async function getBackupDir(): Promise<string> {
  return await invoke("get_backup_dir_command");
}

/** #111: list backup files in the configured directory */
export async function listDatabaseBackups(): Promise<BackupFileInfo[]> {
  return await invoke("list_database_backups_command");
}

/** #111: create a manual database backup */
export async function createDatabaseBackup(): Promise<BackupResult> {
  return await invoke("create_database_backup_command");
}

/** #111: restore database from a backup file path */
export async function restoreDatabaseBackup(
  path: string
): Promise<BackupResult> {
  return await invoke("restore_database_backup_command", { path });
}

/** #74: read-only missing-file / orphan-cache check */
export async function checkMissingFiles(): Promise<MissingReconcileReport> {
  return await invoke("check_missing_files_command");
}

/** #74: confirmed cleanup after check */
export async function cleanupMissingFiles(
  options: MissingCleanupOptions
): Promise<MissingCleanupResult> {
  return await invoke("cleanup_missing_files_command", { options });
}

export async function listFollows(): Promise<Follow[]> {
  return await invoke("list_follows_command");
}

/** Sends the name to the configured StashDB */
export async function searchFollowCandidates(
  kind: NameKind,
  name: string
): Promise<FollowSearch> {
  return await invoke("search_follow_candidates_command", { kind, name });
}

export async function followName(
  kind: NameKind,
  name: string,
  candidate: FollowCandidate
): Promise<Follow> {
  return await invoke("follow_command", { kind, name, candidate });
}

export async function unfollow(id: number): Promise<boolean> {
  return await invoke("unfollow_command", { id });
}

export async function checkFollows(): Promise<FollowCheck> {
  return await invoke("check_follows_command");
}

/** Follow a public RSS or Atom address */
export async function followFeed(url: string): Promise<Follow> {
  return await invoke("follow_feed_command", { url });
}

export async function listReleases(status: ReleaseStatus): Promise<Release[]> {
  return await invoke("list_releases_command", { status });
}

/** New releases that are not in the library yet */
export async function countNewReleases(): Promise<number> {
  return await invoke("count_new_releases_command");
}

export async function setReleaseStatus(
  ids: number[],
  status: ReleaseStatus
): Promise<number> {
  return await invoke("set_release_status_command", { ids, status });
}

/** Returns the number as it was recognised */
export async function addWantedNumber(number: string): Promise<string> {
  return await invoke("add_wanted_number_command", { number });
}
