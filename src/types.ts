export interface FileRecord {
  id: number;
  path: string;
  size: number;
  created_at: string;
  phash: string | null;
  /** processing | ready | scrape_failed | missing */
  status: string;
  /** Seconds from ffprobe (#130); card UI in #131 */
  duration?: number | null;
  width?: number | null;
  height?: number | null;
  video_codec?: string | null;
  audio_codec?: string | null;
  /** Bits per second */
  bitrate?: number | null;
  framerate?: number | null;
  /** Filesystem mtime as unix seconds */
  mtime?: number | null;
  /** FS mtime stamped on last ffprobe attempt (success or failure) */
  media_probed_mtime?: number | null;
  /** User star rating 1..=5 (#109); null/undefined = unset */
  rating?: number | null;
  /** Times opened with OS default player from DAM (#109) */
  play_count?: number;
  /** Last successful default-player open (#109); SQLite DATETIME text */
  last_played_at?: string | null;
}

/** #130 scan-time media probe progress; also used by backfill (#140 N5) */
export interface ScanMediaInfoProgressEvent {
  completed: number;
  total: number;
  currentPath?: string | null;
  fileId?: number | null;
  /** started | batch | finished | failed | cancelled */
  phase: string;
}

/** Codec distribution bucket labels (#140 N4) */
export const codec_bucket_unprobed = "(unprobed)";
export const codec_bucket_probe_failed = "(probe_failed)";
export const codec_bucket_none = "(none)";

/** Aggregated codec / container counts (#130 / #140) */
export interface CodecCount {
  name: string;
  count: number;
}

export interface CodecDistribution {
  videoCodecs: CodecCount[];
  audioCodecs: CodecCount[];
  containers: CodecCount[];
}

/** #140 N5 media-info backfill command result */
export interface MediaInfoBackfillResult {
  filled: number;
  processed: number;
  cancelled: boolean;
}

export interface Metadata {
  file_id: number;
  title: string | null;
  studio: string | null;
  release_date: string | null;
  summary: string | null;
  cover_image: string | null;
  sprite_sheet_path: string | null;
  source_type: string | null;
}

export interface Tag {
  id: number;
  name: string;
  category: string | null;
}

export interface SuspectedDuplicateInfo {
  keeperId: number;
  keeperPath: string;
  distance: number;
}

export interface PathCollisionInfo {
  desiredPath: string;
  occupantFileId?: number | null;
}

/** External scrape source id (#108) */
export interface ScrapeSourceId {
  fileId: number;
  source: string;
  remoteId: string;
  updatedAt: string;
  url?: string | null;
}

export interface FileWithMetadata {
  file: FileRecord;
  metadata: Metadata | null;
  tags: Tag[];
  sourceIds?: ScrapeSourceId[];
  suspectedDuplicate?: SuspectedDuplicateInfo | null;
  pathCollision?: PathCollisionInfo | null;
  /** Files.organized_at for card organized check (#131) */
  organizedAt?: string | null;
  /** True when metadata_merge_pending has rows for this file (#131) */
  metadataMergePending?: boolean;
  /** True when scrape_choice_pending has a row for this file (#131 + #134) */
  scrapeChoicePending?: boolean;
}

/** #99 / #109 library sort field */
export type LibrarySortField =
  | "createdAt"
  | "title"
  | "path"
  | "size"
  | "rating"
  | "playCount"
  | "lastPlayedAt";

/** #99 library sort direction */
export type LibrarySortDir = "asc" | "desc";

/** #134 pending-attention filter kinds */
export type LibraryPendingKind =
  | "all"
  | "review"
  | "candidates"
  | "scrapeFailed"
  | "suspectedDuplicate"
  | "pathCollision"
  | "missing";

export type LibraryHealthKind =
  | "missingCover"
  | "missingDetails"
  | "missingPreview"
  | "unreadable";

export interface HealthReport {
  total: number;
  /** Opening `query` in the library lists exactly `count` files */
  items: { key: string; count: number; query: LibraryQuery }[];
}

/** #99 filter / sort / pagination input */
export interface LibraryQuery {
  tagIds?: number[];
  pathPrefix?: string | null;
  status?: string | null;
  studio?: string | null;
  hasMetadata?: boolean | null;
  titleContains?: string | null;
  /** #134 pending-attention filter */
  pendingKind?: LibraryPendingKind | null;
  minRating?: number | null;
  unrated?: boolean | null;
  /** Longer video side in px: inclusive min, exclusive max */
  minLongSide?: number | null;
  maxLongSide?: number | null;
  videoCodec?: string | null;
  /** Seconds */
  minDuration?: number | null;
  maxDuration?: number | null;
  /** Bytes */
  minSize?: number | null;
  maxSize?: number | null;
  played?: boolean | null;
  /** Never played, or last played at least this many days ago */
  notPlayedDays?: number | null;
  health?: LibraryHealthKind | null;
  sortBy?: LibrarySortField | null;
  sortDir?: LibrarySortDir | null;
  page?: number | null;
  pageSize?: number | null;
}

/** Saved library query, evaluated live */
export interface SmartList {
  id: number;
  name: string;
  query: LibraryQuery;
  origin: "user" | "ai";
  createdAt: string;
  updatedAt: string;
}

/** #99 paginated library result */
export interface LibraryQueryResult {
  items: FileWithMetadata[];
  total: number;
  page: number;
  pageSize: number;
}

/** #110 tags / actors edit mode */
export type CollectionEditMode = "keep" | "add" | "remove" | "replace";

/** #110 studio edit mode */
export type StudioEditMode = "keep" | "set" | "clear";

/** #110 one tags or actors edit op */
export interface CollectionEditOp {
  mode: CollectionEditMode;
  names?: string[];
}

/** #110 studio edit op */
export interface StudioEditOp {
  mode: StudioEditMode;
  value?: string | null;
}

/** #110 batch edit request */
export interface BatchEditFilesMetadataRequest {
  fileIds: number[];
  tags?: CollectionEditOp | null;
  actors?: CollectionEditOp | null;
  studio?: StudioEditOp | null;
}

/** #110 batch edit result summary */
export interface BatchEditFilesMetadataResult {
  affectedFiles: number;
  tagsChanged: number;
  actorsChanged: number;
  studioChanged: number;
  changeBatchId?: number | null;
}

/** #134 pending-attention counts (DISTINCT file ids; all = union) */
export interface LibraryPendingCounts {
  all: number;
  review: number;
  candidates: number;
  scrapeFailed: number;
  suspectedDuplicate: number;
  pathCollision: number;
  missing: number;
}

/** #101 category page row (tags / actors / studios) */
export interface CategoryListItem {
  id?: number | null;
  name: string;
  fileCount: number;
  /** Old names merged into this one */
  aliases?: string[];
}

export type NameKind = "actor" | "studio";

export interface NameMerge {
  id: number;
  kind: NameKind;
  canonical: string;
  mergedNames: string[];
  affectedFiles: number;
}

export interface NameMergeUndo {
  restoredFiles: number;
  /** Edited after the merge, so left as they are */
  skippedFiles: number;
}

/** #101 category list sort field */
export type CategorySortBy = "fileCount" | "name";

/** #101 category list sort direction */
export type CategorySortDir = "asc" | "desc";

/** #101 category list query */
export interface CategoryListQuery {
  nameContains?: string | null;
  sortBy?: CategorySortBy | null;
  sortDir?: CategorySortDir | null;
}

/** #101 taxonomy browse kinds */
export type CategoryKind = "tags" | "studios" | "actors";

/** #100 folder tree node from indexed Files.path */
export interface FolderTreeNode {
  path: string;
  name: string;
  directCount: number;
  totalCount: number;
  children: FolderTreeNode[];
  /** Catch-all root for paths outside scan directories */
  synthetic?: boolean;
}

/** #132 single-file detail (FileWithMetadata + organize batch fields; no DB schema change) */
export interface FileDetail extends FileWithMetadata {
  lastOrganizeBatchId?: number | null;
  lastOrganizeBatchAt?: string | null;
  /** Tags on this file that were added through the AI interface */
  aiTagIds?: number[];
}

/** How an AI assistant starts the interface */
export interface AiConnection {
  command: string;
  args: string[];
}

export interface AiTagBatch {
  id: number;
  createdAt: string;
  fileCount: number;
  tagNames: string[];
}

export interface ScanResult {
  imported_count: number;
  /** Folders or files the scan could not read; the reasons are in ErrorLog */
  unreadable_count: number;
  file_ids: number[];
}

/** Manual pick row when a scrape source returns multiple hits (#103) */
export interface ScrapeCandidate {
  sourceId: string;
  title?: string | null;
  date?: string | null;
  studio?: string | null;
  performers: string[];
  thumbnailUrl?: string | null;
  /** scenes | jav | stashdb */
  kind: string;
  summary?: string | null;
  tags?: string[];
}

/** #134 parked ThePornDB multi-match */
export interface ScrapeChoicePending {
  fileId: number;
  source: string;
  candidates: ScrapeCandidate[];
  createdAt: string;
}

export interface ScrapeResult {
  success: boolean;
  metadata: Metadata | null;
  tags: Tag[] | null;
  error: string | null;
  /** ADR 0002: number of fields auto-filled this scrape */
  filled_count?: number | null;
  /** ADR 0002: durable conflicts awaiting review */
  pending_count?: number | null;
  /** ADR 0002: metadata change batch id for A1 undo */
  change_batch_id?: number | null;
  /** Present when the user must pick among multiple scrape hits */
  candidates?: ScrapeCandidate[] | null;
  needs_choice?: boolean | null;
}

/** Durable scrape conflict awaiting keep|adopt (#119) */
export interface MetadataMergePending {
  id: number;
  fileId: number;
  field: string;
  currentValue?: string | null;
  proposedValue?: string | null;
  currentOrigin?: string | null;
  proposedSource: string;
  defaultAction: string;
  scrapeRoundId: string;
  createdAt: string;
}

/** Field provenance / lock state (#119) */
export interface FieldProvenance {
  fileId: number;
  field: string;
  origin: string;
  locked: boolean;
  updatedAt: string;
}

export type MetadataMergeResolveAction = "keep" | "adopt";

/** Per scrape source toggle / order / throttle (#97) */
export interface ScraperSourceSettings {
  enabled: boolean;
  /** Lower number = higher priority */
  priority: number;
  /** Delay between requests in milliseconds */
  requestIntervalMs: number;
}

/** Automatic DB backup schedule (#111) — matches settings.json snake_case */
export type BackupSchedule = "off" | "on_startup" | "daily";

export type LibraryViewSetting = "grid" | "list" | "wall";
export type AppLogLevelSetting =
  | "error"
  | "warn"
  | "info"
  | "debug"
  | "trace";
/** Sprite / VTT frame density (#75) */
export type ThumbnailDensitySetting = "low" | "medium" | "high";

export interface AppSettings {
  scanDirectories: string[];
  avdcPath: string;
  stashdbUrl: string;
  /** StashDB GraphQL ApiKey (stored in local settings.json only) */
  stashdbApiKey: string;
  theporndbUrl: string;
  /** ThePornDB Bearer token (settings only; query is #103) */
  theporndbApiToken: string;
  avdcSource: ScraperSourceSettings;
  stashdbSource: ScraperSourceSettings;
  theporndbSource: ScraperSourceSettings;
  outputTemplate: string;
  /** Absolute root for relative organize templates (#124) */
  organizeOutputRoot: string;
  /** Paths excluded from organize preview and one-click organize (#124) */
  organizeExcludePaths: string[];
  /** Max Hamming distance for near-phash suspected matches (default 4) */
  nearPhashMaxDistance: number;
  /** Optional backup folder; empty uses app data backups/ */
  backupDir: string;
  /** Keep newest N backup files (min 1) */
  backupRetentionCount: number;
  /** off / on_startup / daily */
  backupSchedule: BackupSchedule;
  /** Last successful automatic backup (UTC millis); optional */
  lastAutoBackupAtMs?: number | null;
  /** Scan: compute perceptual hash (default true) */
  scanComputePhash: boolean;
  /** Scan: extract cover thumbnail (default true) */
  scanGenerateCover: boolean;
  /** Scan / pipeline preview: generate sprite (default true) */
  scanGenerateSprite: boolean;
  /** Sprite / VTT frame density low/medium/high (default medium) (#75) */
  thumbnailDensity: ThumbnailDensitySetting;
  /** Skip cover/sprite when free disk MB is below this (0 disables) (#75) */
  minFreeDiskMb: number;
  /** Task queue worker concurrency (1..=16, default 2) */
  queueConcurrency: number;
  /** Max attempts per queue job (1..=10, default 3) */
  queueMaxAttempts: number;
  /** Exclude rules for scan (extensions like `.part` or globs) */
  scanExcludePatterns: string[];
  /** When true force-rescan; when false skip unchanged library rows */
  scanForceRescan: boolean;
  /** Default library layout when localStorage has no override (#98) */
  defaultLibraryView: LibraryViewSetting;
  /** Default page size when URL does not specify pageSize (#98) */
  defaultPageSize: number;
  /** Application log verbosity (#98) */
  logLevel: AppLogLevelSetting;
  /** Write application logs under app data logs/ (#98) */
  logToFile: boolean;
  /** Send errors without private text to the developers (default off) */
  errorReportsEnabled: boolean;
  /** Start watching the scan directories when the program opens (default off) */
  watchOnStartup: boolean;
  /** Look for new releases of followed names once a day (default off) */
  followCheckDaily: boolean;
  /** Ask subtitlecat.com for subtitles from the player */
  subtitlecatEnabled: boolean;
  /** User number rules, tried before the built-in ones (#80) */
  numberRules: NumberRule[];
  /** Let AI assistants on this computer use the MCP interface */
  aiAccessEnabled: boolean;
}

export interface WallVersion {
  fileId: number;
  fileName: string;
  /** `CD1` style marker as written in the file name */
  part: string | null;
  width: number | null;
  height: number | null;
}

/** What came of an `idam://` link opened in the browser or of a restore, or what watching needs */
export interface LinkNotice {
  ok: boolean;
  message: string;
  restore?: boolean;
}

/** One search result on SubtitleCat */
export interface OnlineSubtitle {
  title: string;
  original: string | null;
  page: string;
}

/** A subtitle file converted to WebVTT */
export interface Subtitle {
  name: string;
  vtt: string;
}

/** One release on the play wall */
export interface WallItem {
  number: string | null;
  title: string;
  coverImage: string | null;
  versions: WallVersion[];
}

export type TasteKind = "actor" | "studio" | "tag";

export interface TasteName {
  kind: TasteKind;
  name: string;
  played: number;
  rated: number;
  averageRating: number | null;
  /** Lists every library file with this name */
  query: LibraryQuery;
}

export interface TasteProfile {
  /** Files with a rating or at least one play */
  samples: number;
  required: number;
  names: TasteName[];
  picks: {
    file: FileWithMetadata;
    reasons: { kind: TasteKind; name: string }[];
  }[];
}

/** A person or studio found on StashDB or ThePornDB */
export interface FollowCandidate {
  source: "stashdb" | "theporndb";
  remoteId: string;
  name: string;
  note: string;
}

export interface FollowSearch {
  found: FollowCandidate[];
  /** Why a source could not be searched, while another one answered */
  problems: string[];
}

export interface Follow {
  id: number;
  kind: NameKind;
  /** `feed` is an RSS or Atom address (`remoteId`), not a person or studio */
  source: FollowCandidate["source"] | "feed";
  name: string;
  remoteId: string;
  remoteName: string;
  /** UTC, `YYYY-MM-DD HH:MM:SS` */
  lastCheckedAt: string | null;
  lastError: string | null;
}

export type ReleaseStatus = "new" | "wanted" | "ignored";

export interface Release {
  id: number;
  number: string | null;
  title: string | null;
  studio: string | null;
  releaseDate: string | null;
  followed: string[];
  /** One for each source of the same number */
  links: { name: string; url: string }[];
  ownedFileId: number | null;
}

export interface FollowCheck {
  checked: number;
  failed: number;
  added: number;
}

export interface NumberRule {
  /** Regex, case-insensitive */
  pattern: string;
  /** e.g. `$1-$2`; empty keeps the whole match */
  format: string;
}

export interface NumberRuleTest {
  /** One entry per rule; null when valid */
  errors: (string | null)[];
  number: string | null;
  rule: string | null;
}

export interface BackupFileInfo {
  fileName: string;
  path: string;
  sizeBytes: number;
  modifiedAtMs: number;
}

export interface BackupResult {
  path: string;
  fileName: string;
  sizeBytes: number;
  deletedOldCount: number;
}

/** #74 personal-data flags on a missing file row */
export interface PersonalDataFlags {
  rating: boolean;
  tags: boolean;
  actors: boolean;
  studio: boolean;
  playStats: boolean;
  lockedFields: boolean;
  /** Any Metadata row — treated as protected from hard delete */
  metadata?: boolean;
  /** Files.organized_at set — treated as protected from hard delete */
  organized?: boolean;
}

export interface MissingFileEntry {
  fileId: number;
  path: string;
  size: number;
  phash: string | null;
  status: string;
  hasPersonalData: boolean;
  personalData: PersonalDataFlags;
}

export interface OrphanCacheEntry {
  path: string;
  kind: string;
  sizeBytes: number;
}

export interface MissingReconcileSummary {
  missingWithPersonalDataCount: number;
  missingWithoutPersonalDataCount: number;
  orphanCacheCount: number;
  orphanCacheBytes: number;
}

export interface MissingReconcileReport {
  missingWithPersonalData: MissingFileEntry[];
  missingWithoutPersonalData: MissingFileEntry[];
  orphanCache: OrphanCacheEntry[];
  summary: MissingReconcileSummary;
}

export interface MissingCleanupOptions {
  deleteOrphanCache: boolean;
  deleteRowsWithoutPersonalData: boolean;
}

export interface MissingCleanupResult {
  markedMissingCount: number;
  deletedRowCount: number;
  deletedOrphanCacheCount: number;
  deletedOrphanCacheBytes: number;
  skippedPersonalDataRowCount: number;
  skippedOfflineRowCount?: number;
  orphanCacheSkippedBusy?: boolean;
}

export interface SettingsReset {
  /** Where the broken file is now; null when it was already gone */
  kept: string | null;
  /** Waiting moves that were stopped; they can be retried */
  stoppedJobs: number;
}

/** get_settings_command response (flatten AppSettings + env override metadata) */
export interface SettingsResponse extends AppSettings {
  /** Backend never returns the raw StashDB ApiKey — only this flag (#97) */
  hasStashdbApiKey: boolean;
  /** Backend never returns the raw ThePornDB token — only this flag (#97) */
  hasTheporndbApiToken: boolean;
  /** This build knows where to send error reports */
  errorReportsAvailable: boolean;
  nearPhashEnvOverride: number | null;
  effectiveNearPhashMaxDistance: number;
  queueConcurrencyEnvOverride: number | null;
  effectiveQueueConcurrency: number;
  queueMaxAttemptsEnvOverride: number | null;
  effectiveQueueMaxAttempts: number;
}

/** regenerate_assets_command request (#96) */
export interface RegenerateAssetsRequest {
  fileIds?: number[];
  computePhash: boolean;
  generateCover: boolean;
  generateSprite: boolean;
  force: boolean;
}

export interface RegenerateAssetsResult {
  phashAttempted: number;
  phashWritten: number;
  coverAttempted: number;
  coverWritten: number;
  spriteAttempted: number;
  spriteWritten: number;
}

/** Optional secret wipe flags for save_settings_command (#97) */
export interface SaveSettingsOptions {
  clearStashdbApiKey?: boolean;
  clearTheporndbApiToken?: boolean;
}

export type ResolveSuspectedOutcome =
  | { kind: "confirmed"; fileId: number }
  | {
      kind: "ignored";
      file: FileWithMetadata;
      pipelineEnqueued: boolean;
    };

export type ResolvePathCollisionOutcome =
  | { kind: "suffix"; file: FileWithMetadata; newPath: string }
  | { kind: "skip"; file: FileWithMetadata }
  | {
      kind: "overwrite";
      file: FileWithMetadata;
      newPath: string;
      /** Where the replaced file still is when it could not go to the recycle bin */
      keptOldFile: string | null;
    };

export interface PreviewTemplateResult {
  renderedPath: string;
  template: string;
  baseDir: string;
}

/** Disk state the user saw; sent back so changed files are refused */
export interface DiskState {
  size: number;
  mtime: number | null;
}

export interface DuplicateSide {
  file: FileRecord;
  title: string | null;
  coverImage: string | null;
  tagCount: number;
  /** null when the file is not on disk */
  disk: DiskState | null;
}

export interface DuplicatePair {
  distance: number;
  suspect: DuplicateSide;
  keeper: DuplicateSide;
  recommendedKeepId: number;
}

export interface DuplicateLeftover {
  tombstoneId: number;
  path: string;
  disk: DiskState | null;
  keeperPath: string | null;
  /** Why it cannot be recycled from here */
  blocked: string | null;
}

export interface DuplicateReport {
  pairs: DuplicatePair[];
  leftovers: DuplicateLeftover[];
}

export interface DuplicateTombstone {
  id: number;
  path: string;
  size: number | null;
  phash: string | null;
  keeperId: number | null;
  createdAt: string;
}

export interface WatcherStatus {
  running: boolean;
  watchedPaths: string[];
  /** Why nothing, or not every folder, is being watched */
  problem: string | null;
  /** Old videos in the folders that wait for the user's decision */
  waiting: number;
}

export interface WatcherFileEvent {
  path: string;
  kind: string;
  fileId: number | null;
  error: string | null;
}

/** Progress from automatic scrape → move → preview pipeline */
export interface PipelineProgressEvent {
  fileId: number;
  path: string;
  /** scrape | move | preview | done | pipeline */
  step: string;
  /** started | ok | failed | skipped | completed_with_errors */
  status: string;
  message: string | null;
  newPath: string | null;
}

/** Progress from background task queue (phash / pipeline jobs) */
export interface TaskQueueProgressEvent {
  jobId: number;
  fileId: number;
  /** pipeline | phash */
  kind: string;
  /** queued | running | succeeded | failed | cancelled */
  state: string;
  attempt: number;
  message: string | null;
  retryable: boolean;
}

/** Progress while scan import computes phashes in batches */
export interface ScanPhashProgressEvent {
  completed: number;
  total: number;
  currentPath: string | null;
  fileId: number | null;
  /** started | batch | finished | failed */
  phase: string;
}

/** Progress while background scan cover extraction runs */
export interface ScanCoverProgressEvent {
  completed: number;
  total: number;
  fileId: number | null;
  /** started | progress | finished | failed */
  phase: string;
}

export interface TaskQueueJobView {
  jobId: number;
  fileId: number;
  kind: string;
  state: string;
  attempt: number;
  maxAttempts: number;
  error: string | null;
  retryable: boolean;
  /** Its video was about to be moved when the settings were reset */
  stoppedByReset: boolean;
}

export interface TaskQueueStatus {
  concurrency: number;
  pending: number;
  running: number;
  failed: number;
  succeeded: number;
  jobs: TaskQueueJobView[];
}

export interface PipelineOptionsInput {
  enableScrape?: boolean;
  enableMove?: boolean;
  enablePreview?: boolean;
}

export interface EnqueueResult {
  jobIds: number[];
  enqueued: number;
  skipped: number;
  /** Files past the limit of one request; ask again for these */
  notQueued: number[];
  /** Why one-click organize could not do more */
  notice?: string | null;
}

/** #73 batch organize preview row */
export interface OrganizePreviewItem {
  fileId: number;
  srcPath: string;
  dstPath: string;
  size: number;
  phash: string | null;
  /** move | noop | collision | missing | blocked | error */
  outcome: string;
  detail: string | null;
  occupantFileId: number | null;
}

export interface OrganizePreviewResult {
  items: OrganizePreviewItem[];
  moveCount: number;
  skipCount: number;
}

export interface OrganizeBatchItem {
  id: number;
  batchId: number;
  fileId: number | null;
  srcPath: string;
  dstPath: string;
  size: number;
  phash: string | null;
  status: string;
  collision: string | null;
  error: string | null;
  srcOrganizedAt: string | null;
  undoAttempts: number;
}

export interface OrganizeBatch {
  id: number;
  createdAt: string;
  status: string;
  note: string | null;
}

export interface OrganizeExecutePlanItem {
  fileId: number;
  dstPath: string;
}

export interface OrganizeExecuteResult {
  batchId: number;
  moved: number;
  skipped: number;
  failed: number;
  planChanged: number;
  /** Part of `failed`: nobody could tell whether the move went through */
  unfinished?: number;
  items: OrganizeBatchItem[];
}

export interface OrganizeUndoResult {
  batchId: number;
  undone: number;
  refused: number;
  canRetry: boolean;
  hint: string | null;
  batch: OrganizeBatch;
  items: OrganizeBatchItem[];
}

export interface ConnectivityCheck {
  ok: boolean;
  message: string;
}

export interface ConnectivityReport {
  ffmpeg: ConnectivityCheck;
  avdc: ConnectivityCheck;
  stashdb: ConnectivityCheck;
  theporndb: ConnectivityCheck;
  /** Enabled scrape sources in priority order */
  scrapeOrder: string[];
}

export interface ErrorLogEntry {
  id: number;
  createdAt: string;
  category: string;
  fileId: number | null;
  path: string | null;
  message: string;
  detail: string | null;
  /** Severity: error / warn / info (#98) */
  level: string;
}

