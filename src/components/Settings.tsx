import { useState, useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  scanMultipleDirectories,
  checkFFmpegAvailable,
  getSettings,
  resetBrokenSettings,
  saveSettings,
  startWatcher,
  stopWatcher,
  getWatcherStatus,
  answerWaitingVideos,
  getTaskQueueStatus,
  retryTask,
  testConnectivity,
  canonicalizePath,
  previewOutputTemplate,
  getBackupDir,
  listDatabaseBackups,
  createDatabaseBackup,
  restoreDatabaseBackup,
  regenerateAssets,
  checkMissingFiles,
  cleanupMissingFiles,
  backfillMediaInfo,
  cancelBackfillMediaInfo,
  queryCodecDistribution,
} from "../api";
import type {
  AppLogLevelSetting,
  AppSettings,
  BackupFileInfo,
  BackupSchedule,
  CodecDistribution,
  ConnectivityReport,
  DuplicateTombstone,
  LibraryViewSetting,
  MissingCleanupOptions,
  MissingReconcileReport,
  PipelineProgressEvent,
  SaveSettingsOptions,
  ScanMediaInfoProgressEvent,
  ScanPhashProgressEvent,
  TaskQueueProgressEvent,
  TaskQueueStatus,
  ThumbnailDensitySetting,
  WatcherFileEvent,
  WatcherStatus,
} from "../types";
import {
  is_absolute_path,
  organize_paths_absolute_error,
} from "../utils/absolutePath";
import {
  backup_schedule_options,
  clamp_backup_retention_count,
  default_backup_retention_count,
  format_backup_modified_at,
  format_backup_size,
  handle_confirm_restore,
  sort_backups_newest_first,
} from "../utils/dbBackupSettings";
import {
  default_missing_cleanup_options,
  format_orphan_cache_bytes,
  handle_confirm_missing_cleanup,
} from "../utils/missingReconcileSettings";
import {
  format_backfill_media_info_progress,
  format_codec_distribution_summary,
} from "../utils/codecDistribution";
import { settle_listen_promise } from "../utils/eventListen";
import { on_library_changed } from "../utils/libraryChanged";
import { format_scan_phash_progress } from "../utils/scanPhashProgress";
import {
  clamp_queue_concurrency,
  clamp_queue_max_attempts,
  default_queue_concurrency,
  default_queue_max_attempts,
  format_exclude_patterns_text,
  parse_exclude_patterns_text,
} from "../utils/scanQueueSettings";
import {
  move_scrape_source,
  ordered_scrape_source_keys,
  scrape_source_labels,
  secret_status_label,
  theporndb_url_insecure_scheme_warning,
  type scrape_source_key,
} from "../utils/scraperSettings";
import {
  refresh_tombstone_list,
  remove_tombstone_and_refresh,
} from "../utils/tombstoneSettings";
import { ask } from "../utils/ask";
import { useUnsavedChanges } from "../utils/unsavedChanges";
import AiAccessPanel from "./AiAccessPanel";
import NumberRulesPanel from "./NumberRulesPanel";
import {
  clamp_min_free_disk_mb,
  default_min_free_disk_mb,
  default_thumbnail_density,
  parse_thumbnail_density,
  thumbnail_density_options,
} from "../utils/thumbnailMediaSettings";
import {
  app_log_level_options,
  clamp_default_page_size,
  library_page_size_options,
  library_view_setting_options,
  parse_app_log_level,
  parse_default_library_view,
} from "../utils/uiSettingsDefaults";

const default_source = {
  enabled: true,
  priority: 1,
  requestIntervalMs: 1000,
};

const default_settings: AppSettings = {
  scanDirectories: [],
  avdcPath: "",
  stashdbUrl: "https://stashdb.org/graphql",
  stashdbApiKey: "",
  theporndbUrl: "https://api.theporndb.net",
  theporndbApiToken: "",
  avdcSource: { ...default_source, priority: 1 },
  stashdbSource: { ...default_source, priority: 2 },
  theporndbSource: { ...default_source, enabled: false, priority: 3 },
  outputTemplate: "{{studio}}/{{date}}_{{title}}.{{ext}}",
  organizeOutputRoot: "",
  organizeExcludePaths: [],
  nearPhashMaxDistance: 4,
  backupDir: "",
  backupRetentionCount: default_backup_retention_count,
  backupSchedule: "off",
  lastAutoBackupAtMs: null,
  scanComputePhash: true,
  scanGenerateCover: true,
  scanGenerateSprite: true,
  thumbnailDensity: default_thumbnail_density,
  minFreeDiskMb: default_min_free_disk_mb,
  queueConcurrency: default_queue_concurrency,
  queueMaxAttempts: default_queue_max_attempts,
  scanExcludePatterns: [],
  scanForceRescan: false,
  defaultLibraryView: "grid",
  defaultPageSize: 40,
  logLevel: "info",
  logToFile: false,
  errorReportsEnabled: false,
  watchOnStartup: false,
  followCheckDaily: false,
  subtitlecatEnabled: false,
  numberRules: [],
  aiAccessEnabled: false,
};

const legacy_settings_key = "intelligent_dam_settings";

function settings_from_response(loaded: AppSettings): AppSettings {
  return {
    scanDirectories: loaded.scanDirectories ?? default_settings.scanDirectories,
    avdcPath: loaded.avdcPath ?? "",
    stashdbUrl: loaded.stashdbUrl || default_settings.stashdbUrl,
    stashdbApiKey: loaded.stashdbApiKey ?? "",
    theporndbUrl: loaded.theporndbUrl || default_settings.theporndbUrl,
    theporndbApiToken: loaded.theporndbApiToken ?? "",
    avdcSource: { ...default_settings.avdcSource, ...loaded.avdcSource },
    stashdbSource: {
      ...default_settings.stashdbSource,
      ...loaded.stashdbSource,
    },
    theporndbSource: {
      ...default_settings.theporndbSource,
      ...loaded.theporndbSource,
    },
    outputTemplate: loaded.outputTemplate || default_settings.outputTemplate,
    organizeOutputRoot: loaded.organizeOutputRoot ?? "",
    organizeExcludePaths: loaded.organizeExcludePaths ?? [],
    nearPhashMaxDistance:
      loaded.nearPhashMaxDistance ?? default_settings.nearPhashMaxDistance,
    backupDir: loaded.backupDir ?? "",
    backupRetentionCount: clamp_backup_retention_count(
      loaded.backupRetentionCount ?? default_settings.backupRetentionCount
    ),
    backupSchedule: (loaded.backupSchedule ??
      default_settings.backupSchedule) as BackupSchedule,
    lastAutoBackupAtMs: loaded.lastAutoBackupAtMs ?? null,
    scanComputePhash:
      loaded.scanComputePhash ?? default_settings.scanComputePhash,
    scanGenerateCover:
      loaded.scanGenerateCover ?? default_settings.scanGenerateCover,
    scanGenerateSprite:
      loaded.scanGenerateSprite ?? default_settings.scanGenerateSprite,
    thumbnailDensity: parse_thumbnail_density(
      loaded.thumbnailDensity
    ) as ThumbnailDensitySetting,
    minFreeDiskMb: clamp_min_free_disk_mb(
      loaded.minFreeDiskMb ?? default_settings.minFreeDiskMb
    ),
    queueConcurrency: clamp_queue_concurrency(
      loaded.queueConcurrency ?? default_settings.queueConcurrency
    ),
    queueMaxAttempts: clamp_queue_max_attempts(
      loaded.queueMaxAttempts ?? default_settings.queueMaxAttempts
    ),
    scanExcludePatterns: loaded.scanExcludePatterns ?? [],
    scanForceRescan: loaded.scanForceRescan ?? default_settings.scanForceRescan,
    defaultLibraryView: parse_default_library_view(
      loaded.defaultLibraryView
    ) as LibraryViewSetting,
    defaultPageSize: clamp_default_page_size(
      loaded.defaultPageSize,
      default_settings.defaultPageSize
    ),
    logLevel: parse_app_log_level(loaded.logLevel) as AppLogLevelSetting,
    logToFile: Boolean(loaded.logToFile),
    errorReportsEnabled: Boolean(loaded.errorReportsEnabled),
    watchOnStartup: Boolean(loaded.watchOnStartup),
    followCheckDaily: Boolean(loaded.followCheckDaily),
    subtitlecatEnabled: Boolean(loaded.subtitlecatEnabled),
    numberRules: loaded.numberRules ?? [],
    aiAccessEnabled: Boolean(loaded.aiAccessEnabled),
  };
}

const settings_sections = [
  "掃描與產生",
  "目錄監控",
  "刮削來源",
  "番號規則",
  "新作檢查",
  "線上字幕",
  "輸出位置",
  "排除路徑",
  "輸出模板",
  "介面預設",
  "日誌",
  "重複判定",
  "重複檔紀錄",
  "連線測試",
  "消失檔案",
  "備份與還原",
  "AI 接口",
];

/** Text may be empty or out of range while typing; the setting only gets numbers */
function NumberField({
  value,
  onNumber,
  ...input
}: {
  value: number;
  onNumber: (value: number) => void;
  min: number;
  max?: number;
  className: string;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  return (
    <input
      {...input}
      type="number"
      value={draft ?? value}
      onChange={(e) => {
        setDraft(e.target.value);
        if (e.target.value !== "") onNumber(Number(e.target.value));
      }}
      onBlur={() => setDraft(null)}
    />
  );
}

/** The form as it would be saved */
function normalized_form(
  settings: AppSettings,
  excludePatternsText: string
): AppSettings {
  return {
    ...settings,
    scanExcludePatterns: parse_exclude_patterns_text(excludePatternsText),
    queueConcurrency: clamp_queue_concurrency(settings.queueConcurrency),
    queueMaxAttempts: clamp_queue_max_attempts(settings.queueMaxAttempts),
    thumbnailDensity: parse_thumbnail_density(
      settings.thumbnailDensity
    ) as ThumbnailDensitySetting,
    minFreeDiskMb: clamp_min_free_disk_mb(settings.minFreeDiskMb),
    backupRetentionCount: clamp_backup_retention_count(
      settings.backupRetentionCount
    ),
  };
}

export default function Settings() {
  const [settings, setSettings] = useState<AppSettings>(default_settings);
  /** What is on disk, as far as this page knows */
  const [savedSettings, setSavedSettings] =
    useState<AppSettings>(default_settings);
  const [nearPhashDraft, setNearPhashDraft] = useState(
    String(default_settings.nearPhashMaxDistance)
  );
  const [nearPhashEnvOverride, setNearPhashEnvOverride] = useState<
    number | null
  >(null);
  const [effectiveNearPhash, setEffectiveNearPhash] = useState(
    default_settings.nearPhashMaxDistance
  );
  const [queueConcurrencyEnvOverride, setQueueConcurrencyEnvOverride] =
    useState<number | null>(null);
  const [effectiveQueueConcurrency, setEffectiveQueueConcurrency] = useState(
    default_settings.queueConcurrency
  );
  const [queueMaxAttemptsEnvOverride, setQueueMaxAttemptsEnvOverride] =
    useState<number | null>(null);
  const [effectiveQueueMaxAttempts, setEffectiveQueueMaxAttempts] = useState(
    default_settings.queueMaxAttempts
  );
  const [excludePatternsText, setExcludePatternsText] = useState("");
  /** The form 儲存設定 is writing right now */
  const [savingForm, setSavingForm] = useState<string | null>(null);
  const form = JSON.stringify(normalized_form(settings, excludePatternsText));
  useUnsavedChanges(
    form !==
      JSON.stringify(
        normalized_form(
          savedSettings,
          format_exclude_patterns_text(savedSettings.scanExcludePatterns)
        )
      ),
    form === savingForm,
    form
  );
  const [regenPhash, setRegenPhash] = useState(true);
  const [regenCover, setRegenCover] = useState(true);
  const [regenSprite, setRegenSprite] = useState(true);
  const [regenForce, setRegenForce] = useState(false);
  const [regenBusy, setRegenBusy] = useState(false);
  const [regenMessage, setRegenMessage] = useState<string | null>(null);
  const [mediaBackfillBusy, setMediaBackfillBusy] = useState(false);
  const [mediaBackfillProgress, setMediaBackfillProgress] =
    useState<ScanMediaInfoProgressEvent | null>(null);
  const [mediaBackfillMessage, setMediaBackfillMessage] = useState<
    string | null
  >(null);
  const [codecDistribution, setCodecDistribution] =
    useState<CodecDistribution | null>(null);
  const [newDirectory, setNewDirectory] = useState("");
  const [newExcludePath, setNewExcludePath] = useState("");
  const [scanning, setScanning] = useState(false);
  const [scanResult, setScanResult] = useState<string | null>(null);
  const [scanPhashProgress, setScanPhashProgress] =
    useState<ScanPhashProgressEvent | null>(null);
  const [ffmpegAvailable, setFFmpegAvailable] = useState<boolean | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [watcherStatus, setWatcherStatus] = useState<WatcherStatus>({
    running: false,
    watchedPaths: [],
    problem: null,
    waiting: 0,
  });
  const [watcherBusy, setWatcherBusy] = useState(false);
  const [watcherMessage, setWatcherMessage] = useState<string | null>(null);
  const [queueStatus, setQueueStatus] = useState<TaskQueueStatus | null>(null);
  const [queueMessage, setQueueMessage] = useState<string | null>(null);
  const [connectivity, setConnectivity] = useState<ConnectivityReport | null>(
    null
  );
  const [connectivityBusy, setConnectivityBusy] = useState(false);
  const [hasStashdbApiKey, setHasStashdbApiKey] = useState(false);
  const [errorReportsAvailable, setErrorReportsAvailable] = useState(false);
  const [hasTheporndbApiToken, setHasTheporndbApiToken] = useState(false);
  const [tombstones, setTombstones] = useState<DuplicateTombstone[]>([]);
  const [tombstoneBusyId, setTombstoneBusyId] = useState<number | null>(null);
  const [tombstoneMessage, setTombstoneMessage] = useState<string | null>(null);
  const [templatePreview, setTemplatePreview] = useState<string | null>(null);
  const [templatePreviewError, setTemplatePreviewError] = useState<
    string | null
  >(null);
  const [templatePreviewBusy, setTemplatePreviewBusy] = useState(false);
  const [resolvedBackupDir, setResolvedBackupDir] = useState<string>("");
  const [backups, setBackups] = useState<BackupFileInfo[]>([]);
  const [backupBusy, setBackupBusy] = useState(false);
  const [restoreBusyPath, setRestoreBusyPath] = useState<string | null>(null);
  const [backupMessage, setBackupMessage] = useState<string | null>(null);
  /** This page shows how its restore ended; after leaving it, a notice does */
  const [restoreShown, setRestoreShown] = useState(false);
  const [manualRestorePath, setManualRestorePath] = useState("");
  const [missingReport, setMissingReport] =
    useState<MissingReconcileReport | null>(null);
  const [missingCleanupOptions, setMissingCleanupOptions] =
    useState<MissingCleanupOptions>({ ...default_missing_cleanup_options });
  const [missingBusy, setMissingBusy] = useState(false);
  const [missingMessage, setMissingMessage] = useState<string | null>(null);

  useEffect(() => {
    loadSettings();
    checkFFmpeg();
    refreshWatcherStatus();
    refreshQueueStatus();
    void refreshTombstones();
    void refreshBackups();
    // A restore asked for before this page was opened again may end now
    return on_library_changed(() => {
      void refreshBackups();
      void refreshQueueStatus();
    });
  }, []);

  const refreshTombstones = async () => {
    try {
      setTombstones(await refresh_tombstone_list());
    } catch (e) {
      console.error("Failed to list tombstones:", e);
    }
  };

  const refreshBackups = async () => {
    try {
      const [dir, rows] = await Promise.all([
        getBackupDir(),
        listDatabaseBackups(),
      ]);
      setResolvedBackupDir(dir);
      setBackups(sort_backups_newest_first(rows));
    } catch (e) {
      console.error("Failed to list backups:", e);
      setBackupMessage(
        `無法載入備份清單: ${e instanceof Error ? e.message : String(e)}`
      );
    }
  };

  const handlePickBackupDir = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "選擇備份資料夾",
      });
      if (typeof selected === "string" && selected.trim()) {
        const canon = await canonicalizePath(selected);
        setSettings((prev) => ({ ...prev, backupDir: canon || selected }));
      }
    } catch (e) {
      console.error("Failed to pick backup dir:", e);
    }
  };

  const handleCreateBackup = async () => {
    try {
      setBackupBusy(true);
      setBackupMessage(null);
      // Persist current backup settings before creating so path/retention apply
      if (!loadError) {
        await save_only({
          backupDir: settings.backupDir,
          backupRetentionCount: clamp_backup_retention_count(
            settings.backupRetentionCount
          ),
        });
      }
      const result = await createDatabaseBackup();
      setBackupMessage(
        `備份完成：${result.fileName}（${format_backup_size(result.sizeBytes)}）`
      );
      await refreshBackups();
    } catch (e) {
      setBackupMessage(
        `備份失敗: ${e instanceof Error ? e.message : String(e)}`
      );
    } finally {
      setBackupBusy(false);
    }
  };

  const handleRestoreBackup = async (path: string, label: string) => {
    const confirmed = await handle_confirm_restore(label);
    if (!confirmed) {
      return;
    }
    try {
      setRestoreBusyPath(path);
      setRestoreShown(true);
      setBackupMessage(null);
      const pre = await restoreDatabaseBackup(path);
      setBackupMessage(
        `還原完成。還原前安全備份：${pre.fileName}。請確認資料庫狀態。`
      );
      await Promise.all([refreshBackups(), refreshQueueStatus()]);
    } catch (e) {
      setBackupMessage(
        `還原失敗: ${e instanceof Error ? e.message : String(e)}`
      );
      // The one that is running was asked for earlier, so only a notice tells how it ends
      if (String(e).includes("已經在還原備份")) setRestoreShown(false);
    } finally {
      setRestoreBusyPath(null);
    }
  };

  const handlePickRestoreFile = async () => {
    try {
      const selected = await open({
        multiple: false,
        title: "選擇備份檔",
        filters: [{ name: "SQLite", extensions: ["db"] }],
      });
      if (typeof selected === "string" && selected.trim()) {
        setManualRestorePath(selected);
      }
    } catch (e) {
      console.error("Failed to pick restore file:", e);
    }
  };

  const handleCheckMissingFiles = async () => {
    try {
      setMissingBusy(true);
      setMissingMessage(null);
      const report = await checkMissingFiles();
      setMissingReport(report);
      setMissingMessage(
        `檢查完成：含個人資料 ${report.summary.missingWithPersonalDataCount} 筆、無個人資料 ${report.summary.missingWithoutPersonalDataCount} 筆、孤兒快取 ${report.summary.orphanCacheCount} 個（約 ${format_orphan_cache_bytes(report.summary.orphanCacheBytes)}）`
      );
    } catch (e) {
      setMissingMessage(
        `檢查失敗: ${e instanceof Error ? e.message : String(e)}`
      );
    } finally {
      setMissingBusy(false);
    }
  };

  const handleCleanupMissingFiles = async () => {
    if (!missingReport) {
      setMissingMessage("請先執行「檢查消失檔案」");
      return;
    }
    const confirmed = await handle_confirm_missing_cleanup(
      missingReport.summary,
      missingCleanupOptions
    );
    if (!confirmed) {
      return;
    }
    try {
      setMissingBusy(true);
      setMissingMessage(null);
      const result = await cleanupMissingFiles(missingCleanupOptions);
      const left_out = [
        result.skippedOfflineRowCount
          ? `；磁碟離線略過 ${result.skippedOfflineRowCount} 筆`
          : "",
        result.orphanCacheSkippedBusy
          ? "；有工作正在執行，這次沒有清快取，請稍後再試"
          : "",
      ].join("");
      setMissingMessage(
        `清理完成：標為 missing ${result.markedMissingCount} 筆、刪除列 ${result.deletedRowCount} 筆、刪除孤兒快取 ${result.deletedOrphanCacheCount} 個（約 ${format_orphan_cache_bytes(result.deletedOrphanCacheBytes)}）；含個人資料保留 ${result.skippedPersonalDataRowCount} 筆${left_out}`
      );
      const report = await checkMissingFiles();
      setMissingReport(report);
    } catch (e) {
      setMissingMessage(
        `清理失敗: ${e instanceof Error ? e.message : String(e)}`
      );
    } finally {
      setMissingBusy(false);
    }
  };

  const handleRemoveTombstone = async (id: number) => {
    try {
      setTombstoneBusyId(id);
      setTombstoneMessage(null);
      const result = await remove_tombstone_and_refresh(id);
      setTombstones(result.tombstones);
      if (!result.ok) {
        if (result.error !== "已取消") {
          setTombstoneMessage(result.error);
          alert(result.error);
        }
        return;
      }
      setTombstoneMessage(null);
    } finally {
      setTombstoneBusyId(null);
    }
  };

  useEffect(() => {
    let cancelled = false;
    let unlistenStatus: (() => void) | undefined;
    let unlistenFile: (() => void) | undefined;
    let unlistenPipeline: (() => void) | undefined;
    let unlistenQueue: (() => void) | undefined;
    let unlistenScan: (() => void) | undefined;
    let unlistenMediaBackfill: (() => void) | undefined;
    let queue_timer: ReturnType<typeof setTimeout> | undefined;

    listen("watcher-status", () => void refreshWatcherStatus())
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenStatus = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen watcher-status:", err);
      });

    listen<WatcherFileEvent>("watcher-file-detected", (event) => {
      const payload = event.payload;
      if (payload.kind === "waiting") void refreshWatcherStatus();
      if (payload.error) {
        setWatcherMessage(`偵測失敗: ${payload.path} (${payload.error})`);
        return;
      }
      setWatcherMessage(
        `偵測到新檔 (${payload.kind}): ${payload.path}` +
          (payload.fileId != null ? ` #${payload.fileId}` : "") +
          " → 已送入任務佇列"
      );
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenFile = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen watcher events:", err);
      });

    listen<PipelineProgressEvent>("watcher-pipeline-progress", (event) => {
      const p = event.payload;
      const detail = p.message ? ` (${p.message})` : "";
      const relocated = p.newPath ? ` → ${p.newPath}` : "";
      setWatcherMessage(
        `流水線 #${p.fileId} [${p.step}/${p.status}]${relocated}${detail}`
      );
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenPipeline = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen pipeline events:", err);
      });

    listen<TaskQueueProgressEvent>("task-queue-progress", (event) => {
      const p = event.payload;
      const detail = p.message ? ` (${p.message})` : "";
      const failHint =
        p.state === "failed" ? (p.retryable ? " — 可重試" : " — 不可重試") : "";
      setQueueMessage(
        `佇列 job #${p.jobId} file #${p.fileId} [${p.kind}/${p.state}] attempt ${p.attempt}${detail}${failHint}`
      );
      // Every status lists all jobs, and a long queue sends many events
      queue_timer ??= setTimeout(() => {
        queue_timer = undefined;
        void refreshQueueStatus();
      }, 500);
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenQueue = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen task-queue events:", err);
      });

    listen<ScanPhashProgressEvent>("scan-phash-progress", (event) => {
      setScanPhashProgress(event.payload);
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenScan = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen scan-phash-progress:", err);
      });

    listen<ScanMediaInfoProgressEvent>(
      "backfill-media-info-progress",
      (event) => {
        setMediaBackfillProgress(event.payload);
      }
    )
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlistenMediaBackfill = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen backfill-media-info-progress:", err);
      });

    void queryCodecDistribution()
      .then((dist) => setCodecDistribution(dist))
      .catch((err) => {
        console.error("Failed to query codec distribution:", err);
      });

    return () => {
      cancelled = true;
      clearTimeout(queue_timer);
      if (unlistenStatus) {
        unlistenStatus();
      }
      if (unlistenFile) {
        unlistenFile();
      }
      if (unlistenPipeline) {
        unlistenPipeline();
      }
      if (unlistenQueue) {
        unlistenQueue();
      }
      if (unlistenScan) {
        unlistenScan();
      }
      if (unlistenMediaBackfill) {
        unlistenMediaBackfill();
      }
    };
  }, []);

  const migrateLegacySettings = async (
    current: AppSettings
  ): Promise<AppSettings> => {
    const saved = localStorage.getItem(legacy_settings_key);
    if (!saved) {
      return current;
    }

    try {
      const parsed = JSON.parse(saved) as Partial<AppSettings>;
      const hasPersistedData =
        current.scanDirectories.length > 0 ||
        current.avdcPath.trim() !== "" ||
        (current.stashdbUrl.trim() !== "" &&
          current.stashdbUrl !== default_settings.stashdbUrl) ||
        (current.outputTemplate.trim() !== "" &&
          current.outputTemplate !== default_settings.outputTemplate);

      if (hasPersistedData) {
        localStorage.removeItem(legacy_settings_key);
        return current;
      }

      const migrated: AppSettings = {
        ...default_settings,
        ...current,
        ...parsed,
        scanDirectories:
          parsed.scanDirectories ??
          current.scanDirectories ??
          default_settings.scanDirectories,
      };
      await saveSettings(migrated);
      localStorage.removeItem(legacy_settings_key);
      return migrated;
    } catch (e) {
      console.error("Failed to migrate legacy settings:", e);
      return current;
    }
  };

  const loadSettings = async () => {
    try {
      setLoading(true);
      setLoadError(null);
      const loaded = await getSettings();
      setNearPhashEnvOverride(
        loaded.nearPhashEnvOverride === undefined
          ? null
          : loaded.nearPhashEnvOverride
      );
      setEffectiveNearPhash(
        loaded.effectiveNearPhashMaxDistance ?? loaded.nearPhashMaxDistance
      );
      setErrorReportsAvailable(Boolean(loaded.errorReportsAvailable));
      setHasStashdbApiKey(Boolean(loaded.hasStashdbApiKey));
      setHasTheporndbApiToken(Boolean(loaded.hasTheporndbApiToken));
      setQueueConcurrencyEnvOverride(
        loaded.queueConcurrencyEnvOverride === undefined
          ? null
          : loaded.queueConcurrencyEnvOverride
      );
      setEffectiveQueueConcurrency(
        loaded.effectiveQueueConcurrency ?? loaded.queueConcurrency
      );
      setQueueMaxAttemptsEnvOverride(
        loaded.queueMaxAttemptsEnvOverride === undefined
          ? null
          : loaded.queueMaxAttemptsEnvOverride
      );
      setEffectiveQueueMaxAttempts(
        loaded.effectiveQueueMaxAttempts ?? loaded.queueMaxAttempts
      );
      const base = settings_from_response(loaded);
      const resolved = await migrateLegacySettings(base);
      const next = {
        ...default_settings,
        ...resolved,
        // Backend never returns plaintext keys; drafts start empty (#97)
        stashdbApiKey: "",
        theporndbApiToken: "",
      };
      setSettings(next);
      setSavedSettings(next);
      setNearPhashDraft(String(next.nearPhashMaxDistance));
      setExcludePatternsText(
        format_exclude_patterns_text(next.scanExcludePatterns)
      );
    } catch (e) {
      console.error("Failed to load settings:", e);
      setLoadError(e instanceof Error ? e.message : String(e));
      // 不把預設值當成已載入成功 避免用空預設覆寫磁碟上的設定
    } finally {
      setLoading(false);
    }
  };

  const handleResetBrokenSettings = async () => {
    const sure = await ask(
      "要備份壞掉的設定檔並重設嗎？掃描目錄、API 金鑰與整理規則都會回到預設值，需要重新設定。等待中的搬移工作會先停下。原檔會改名保留。"
    );
    if (!sure) {
      return;
    }
    try {
      const { kept, stoppedJobs } = await resetBrokenSettings();
      await Promise.all([loadSettings(), refreshQueueStatus()]);
      const file = kept ? `原檔保留在：${kept}` : "原檔已經不在。";
      const stopped =
        stoppedJobs > 0
          ? `\n已停下 ${stoppedJobs} 個等待搬移的工作，影片還在原位。請先重新設定，再按「重試失敗任務」。`
          : "";
      alert(`設定已重設。${file}${stopped}`);
    } catch (e) {
      alert(`重設失敗: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const assertOrganizePathsAbsolute = (): boolean => {
    const error = organize_paths_absolute_error(
      settings.organizeOutputRoot,
      settings.organizeExcludePaths
    );
    if (error) {
      alert(error);
      return false;
    }
    return true;
  };

  const settings_with_normalized_excludes = () =>
    normalized_form(settings, excludePatternsText);

  /** The page never keeps the secrets, so a saved one is an empty field again */
  const mark_saved = (patch: Partial<AppSettings>) =>
    setSavedSettings((prev) => ({
      ...prev,
      ...patch,
      stashdbApiKey: "",
      theporndbApiToken: "",
    }));

  /** Save only what a button needs: other unsaved edits wait for 儲存設定 */
  const save_only = async (
    patch: Partial<AppSettings>,
    options?: SaveSettingsOptions
  ) => {
    await saveSettings(
      { ...settings_from_response(await getSettings()), ...patch },
      options
    );
    mark_saved(patch);
  };

  /** What the scan and the folder watcher read */
  const scan_settings = () => {
    const next = settings_with_normalized_excludes();
    return {
      scanDirectories: next.scanDirectories,
      scanExcludePatterns: next.scanExcludePatterns,
      scanComputePhash: next.scanComputePhash,
      scanGenerateCover: next.scanGenerateCover,
      scanGenerateSprite: next.scanGenerateSprite,
      scanForceRescan: next.scanForceRescan,
      thumbnailDensity: next.thumbnailDensity,
      minFreeDiskMb: next.minFreeDiskMb,
    };
  };

  const handleSaveSettings = async () => {
    if (loadError) {
      return;
    }
    if (!assertOrganizePathsAbsolute()) {
      return;
    }
    try {
      setSaving(true);
      // Empty password fields mean keep existing secrets on the backend (#97)
      const next = settings_with_normalized_excludes();
      setSavingForm(JSON.stringify(next));
      setSettings(next);
      setExcludePatternsText(
        format_exclude_patterns_text(next.scanExcludePatterns)
      );
      await saveSettings(next);
      mark_saved(next);
      localStorage.removeItem(legacy_settings_key);
      await refreshWatcherStatus();
      await refreshQueueStatus();
      const reloaded = await getSettings();
      setHasStashdbApiKey(Boolean(reloaded.hasStashdbApiKey));
      setHasTheporndbApiToken(Boolean(reloaded.hasTheporndbApiToken));
      setSettings((prev) => ({
        ...prev,
        stashdbApiKey: "",
        theporndbApiToken: "",
      }));
      alert("設定已儲存！");
    } catch (e) {
      alert(`儲存失敗: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setSavingForm(null);
      setSaving(false);
    }
  };

  const handleClearStashdbApiKey = async () => {
    if (loadError) {
      return;
    }
    if (!(await ask("確定清除已儲存的 StashDB API key？"))) {
      return;
    }
    try {
      setSaving(true);
      await save_only({ stashdbApiKey: "" }, { clearStashdbApiKey: true });
      setHasStashdbApiKey(false);
      setSettings((prev) => ({ ...prev, stashdbApiKey: "" }));
    } catch (e) {
      alert(`清除失敗: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleClearTheporndbApiToken = async () => {
    if (loadError) {
      return;
    }
    if (!(await ask("確定清除已儲存的 ThePornDB Bearer token？"))) {
      return;
    }
    try {
      setSaving(true);
      await save_only(
        { theporndbApiToken: "" },
        { clearTheporndbApiToken: true }
      );
      setHasTheporndbApiToken(false);
      setSettings((prev) => ({ ...prev, theporndbApiToken: "" }));
    } catch (e) {
      alert(`清除失敗: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleMoveScrapeSource = (
    key: scrape_source_key,
    direction: "up" | "down"
  ) => {
    setSettings((prev) => move_scrape_source(prev, key, direction));
  };

  const handleRegenerateAssets = async () => {
    if (loadError) {
      return;
    }
    if (!regenPhash && !regenCover && !regenSprite) {
      alert("請至少選擇一項要重跑的產生項目");
      return;
    }
    try {
      setRegenBusy(true);
      setRegenMessage(null);
      const result = await regenerateAssets({
        computePhash: regenPhash,
        generateCover: regenCover,
        generateSprite: regenSprite,
        force: regenForce,
      });
      setRegenMessage(
        `完成：phash ${result.phashWritten}/${result.phashAttempted}、封面 ${result.coverWritten}/${result.coverAttempted}、sprite ${result.spriteWritten}/${result.spriteAttempted}`
      );
    } catch (e) {
      setRegenMessage(
        `重跑失敗: ${e instanceof Error ? e.message : String(e)}`
      );
    } finally {
      setRegenBusy(false);
    }
  };

  const refreshCodecDistribution = async () => {
    try {
      const dist = await queryCodecDistribution();
      setCodecDistribution(dist);
    } catch (e) {
      console.error("Failed to query codec distribution:", e);
    }
  };

  const handleBackfillMediaInfo = async () => {
    if (loadError) {
      return;
    }
    try {
      setMediaBackfillBusy(true);
      setMediaBackfillMessage(null);
      setMediaBackfillProgress(null);
      const result = await backfillMediaInfo();
      if (result.cancelled) {
        setMediaBackfillMessage(
          `已取消：已處理 ${result.processed} 筆、寫入媒體欄位 ${result.filled} 筆`
        );
      } else {
        setMediaBackfillMessage(
          `完成：已處理 ${result.processed} 筆、寫入媒體欄位 ${result.filled} 筆`
        );
      }
      await refreshCodecDistribution();
    } catch (e) {
      setMediaBackfillMessage(
        `補齊失敗: ${e instanceof Error ? e.message : String(e)}`
      );
    } finally {
      setMediaBackfillBusy(false);
      setMediaBackfillProgress(null);
    }
  };

  const handleCancelBackfillMediaInfo = async () => {
    try {
      await cancelBackfillMediaInfo();
    } catch (e) {
      console.error("Failed to cancel media info backfill:", e);
    }
  };

  const checkFFmpeg = async () => {
    try {
      const available = await checkFFmpegAvailable();
      setFFmpegAvailable(available);
    } catch (err) {
      console.error("Failed to check FFmpeg:", err);
      setFFmpegAvailable(false);
    }
  };

  const refreshWatcherStatus = async () => {
    try {
      const status = await getWatcherStatus();
      setWatcherStatus(status);
    } catch (err) {
      console.error("Failed to get watcher status:", err);
    }
  };

  const refreshQueueStatus = async () => {
    try {
      const status = await getTaskQueueStatus();
      setQueueStatus(status);
    } catch (err) {
      console.error("Failed to get task queue status:", err);
    }
  };

  const handleRetryFailed = async () => {
    if (!queueStatus) {
      return;
    }
    const retryable = queueStatus.jobs.filter(
      (j) => j.state === "failed" && j.retryable
    );
    // Old failed scrapes can take long, so they do not go before the stopped moves
    const failed = [
      ...retryable.filter((j) => j.stoppedByReset),
      ...retryable.filter((j) => !j.stoppedByReset),
    ];
    for (const job of failed) {
      try {
        await retryTask(job.jobId);
      } catch (err) {
        console.error("Failed to retry job", job.jobId, err);
        setQueueMessage(
          `重試 job #${job.jobId} 失敗: ${
            err instanceof Error ? err.message : String(err)
          }`
        );
      }
    }
    await refreshQueueStatus();
  };

  const handleStartWatcher = async () => {
    if (loadError) {
      alert("設定載入失敗 請先重新載入");
      return;
    }
    if (settings.scanDirectories.length === 0) {
      alert("請先添加至少一個掃描目錄");
      return;
    }
    try {
      setWatcherBusy(true);
      setWatcherMessage(null);
      await save_only(scan_settings());
      const status = await startWatcher();
      setWatcherMessage(`監控已啟動 (${status.watchedPaths.length} 個目錄)`);
      await refreshWatcherStatus();
    } catch (err) {
      setWatcherMessage(
        `啟動失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setWatcherBusy(false);
    }
  };

  const handleWaitingVideos = async (importThem: boolean) => {
    try {
      setWatcherBusy(true);
      setWatcherStatus(await answerWaitingVideos(importThem));
      setWatcherMessage(
        importThem
          ? "開始入庫。停止監控或關閉程式時，還沒入庫的會留到下次再問"
          : "這些影片會留在原處，不再詢問"
      );
    } catch (err) {
      setWatcherMessage(
        `處理失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setWatcherBusy(false);
    }
  };

  const handleStopWatcher = async () => {
    try {
      setWatcherBusy(true);
      const status = await stopWatcher();
      setWatcherStatus(status);
      setWatcherMessage("監控已停止");
    } catch (err) {
      setWatcherMessage(
        `停止失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setWatcherBusy(false);
    }
  };

  const handleAddDirectory = async () => {
    const raw = newDirectory.trim();
    if (!raw) {
      return;
    }
    let path = raw;
    try {
      path = await canonicalizePath(raw);
    } catch (err) {
      console.error("canonicalize failed", err);
    }
    if (!path) {
      return;
    }
    if (settings.scanDirectories.includes(path)) {
      alert("此目錄已在清單中");
      setNewDirectory("");
      return;
    }
    setSettings({
      ...settings,
      scanDirectories: [...settings.scanDirectories, path],
    });
    setNewDirectory("");
  };

  const handlePickDirectory = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "選擇掃描／監控目錄",
      });
      if (selected == null) {
        return;
      }
      const raw = typeof selected === "string" ? selected : String(selected);
      if (!raw.trim()) {
        return;
      }
      let path = raw;
      try {
        path = await canonicalizePath(raw);
      } catch (err) {
        console.error("canonicalize failed", err);
      }
      if (settings.scanDirectories.includes(path)) {
        alert("此目錄已在清單中");
        return;
      }
      setSettings({
        ...settings,
        scanDirectories: [...settings.scanDirectories, path],
      });
    } catch (err) {
      alert(
        `選擇資料夾失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    }
  };

  const handlePickAvdc = async () => {
    try {
      const selected = await open({
        multiple: false,
        title: "選擇 AV_Data_Capture 腳本",
        filters: [
          { name: "Python", extensions: ["py"] },
          { name: "All", extensions: ["*"] },
        ],
      });
      if (selected == null) {
        return;
      }
      const raw = typeof selected === "string" ? selected : String(selected);
      let path = raw;
      try {
        path = await canonicalizePath(raw);
      } catch (err) {
        console.error("canonicalize failed", err);
      }
      setSettings({ ...settings, avdcPath: path });
    } catch (err) {
      alert(
        `選擇檔案失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    }
  };

  const handleTestConnectivity = async () => {
    try {
      setConnectivityBusy(true);
      // 先寫入刮削來源 讓測試讀到最新路徑／URL／金鑰（空金鑰欄維持既有）
      if (!loadError) {
        await save_only({
          avdcPath: settings.avdcPath,
          avdcSource: settings.avdcSource,
          stashdbUrl: settings.stashdbUrl,
          stashdbApiKey: settings.stashdbApiKey,
          stashdbSource: settings.stashdbSource,
          theporndbUrl: settings.theporndbUrl,
          theporndbApiToken: settings.theporndbApiToken,
          theporndbSource: settings.theporndbSource,
        });
        const reloaded = await getSettings();
        setHasStashdbApiKey(Boolean(reloaded.hasStashdbApiKey));
        setHasTheporndbApiToken(Boolean(reloaded.hasTheporndbApiToken));
        setSettings((prev) => ({
          ...prev,
          stashdbApiKey: "",
          theporndbApiToken: "",
        }));
      }
      const report = await testConnectivity();
      setConnectivity(report);
      setFFmpegAvailable(report.ffmpeg.ok);
    } catch (err) {
      alert(
        `連線測試失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setConnectivityBusy(false);
    }
  };

  const handleRemoveDirectory = (index: number) => {
    setSettings({
      ...settings,
      scanDirectories: settings.scanDirectories.filter((_, i) => i !== index),
    });
  };

  const canonicalize_or_raw = async (raw: string): Promise<string> => {
    let path = raw.trim();
    if (!path) {
      return "";
    }
    try {
      path = await canonicalizePath(path);
    } catch (err) {
      console.error("canonicalize failed", err);
    }
    return path;
  };

  const handlePickOrganizeRoot = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "選擇整理輸出根目錄",
      });
      if (selected == null) {
        return;
      }
      const raw = typeof selected === "string" ? selected : String(selected);
      const path = await canonicalize_or_raw(raw);
      if (!path) {
        return;
      }
      setSettings({ ...settings, organizeOutputRoot: path });
    } catch (err) {
      alert(
        `選擇資料夾失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    }
  };

  const handleClearOrganizeRoot = () => {
    setSettings({ ...settings, organizeOutputRoot: "" });
  };

  const handleAddExcludePath = async () => {
    const path = await canonicalize_or_raw(newExcludePath);
    if (!path) {
      return;
    }
    if (!is_absolute_path(path)) {
      alert(
        `整理排除路徑必須是絕對路徑（例如 /media/games 或 H:/DL/遊戲）: ${path}`
      );
      return;
    }
    if (settings.organizeExcludePaths.includes(path)) {
      alert("此路徑已在排除清單中");
      setNewExcludePath("");
      return;
    }
    setSettings({
      ...settings,
      organizeExcludePaths: [...settings.organizeExcludePaths, path],
    });
    setNewExcludePath("");
  };

  const handlePickExcludePath = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "選擇整理排除路徑",
      });
      if (selected == null) {
        return;
      }
      const raw = typeof selected === "string" ? selected : String(selected);
      const path = await canonicalize_or_raw(raw);
      if (!path) {
        return;
      }
      if (settings.organizeExcludePaths.includes(path)) {
        alert("此路徑已在排除清單中");
        return;
      }
      setSettings({
        ...settings,
        organizeExcludePaths: [...settings.organizeExcludePaths, path],
      });
    } catch (err) {
      alert(
        `選擇資料夾失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    }
  };

  const handleRemoveExcludePath = (index: number) => {
    setSettings({
      ...settings,
      organizeExcludePaths: settings.organizeExcludePaths.filter(
        (_, i) => i !== index
      ),
    });
  };

  const handleScan = async () => {
    if (loadError) {
      alert("設定載入失敗 無法儲存或掃描 請先重新載入");
      return;
    }
    if (settings.scanDirectories.length === 0) {
      alert("請先添加至少一個掃描目錄");
      return;
    }

    try {
      setScanning(true);
      setScanResult(null);
      setScanPhashProgress(null);
      const next = scan_settings();
      await save_only(next);
      const result = await scanMultipleDirectories(next.scanDirectories);
      const unreadable = result.unreadable_count
        ? `有 ${result.unreadable_count} 個位置讀不到，原因請看錯誤紀錄。`
        : "";
      setScanResult(
        `掃描完成！成功匯入 ${result.imported_count} 個檔案。${unreadable}`
      );
    } catch (err) {
      setScanResult(
        `掃描失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setScanning(false);
      setScanPhashProgress(null);
    }
  };

  const theporndb_url_scheme_warning = theporndb_url_insecure_scheme_warning(
    settings.theporndbUrl
  );

  if (loading) {
    return (
      <div>
        <h2 className="text-xl font-semibold text-gray-900 mb-4">設定</h2>
        <p className="text-gray-500">載入設定中...</p>
      </div>
    );
  }

  return (
    <div className="gap-x-6 lg:grid lg:grid-cols-[9rem_minmax(0,56rem)]">
      <h2 className="col-span-2 text-xl font-semibold text-gray-900 mb-4">設定</h2>
      {loadError && (
        <div className="col-span-2 mb-4 rounded-md border border-red-200 bg-red-50 p-4 text-sm text-red-700">
          <p className="font-medium">載入設定失敗</p>
          <p className="mt-1">{loadError}</p>
          <p className="mt-2 text-red-600">
            已停用儲存 避免用空白預設覆寫磁碟上的設定。修好設定檔前，自動整理與監控匯入也會暫停，修好後自動繼續。
          </p>
          <button
            type="button"
            onClick={loadSettings}
            className="mt-3 px-3 py-1 text-sm bg-red-100 rounded hover:bg-red-200"
          >
            重新載入
          </button>
          <button
            type="button"
            onClick={handleResetBrokenSettings}
            className="ml-2 mt-3 px-3 py-1 text-sm bg-red-100 rounded hover:bg-red-200"
          >
            備份壞掉的設定並重設
          </button>
        </div>
      )}
      <nav
        aria-label="設定分區"
        className="sticky top-0 hidden self-start lg:block"
      >
        {settings_sections.map((name) => (
          <button
            key={name}
            type="button"
            onClick={() =>
              document
                .querySelector(`[data-section="${name}"]`)
                ?.scrollIntoView()
            }
            className="block w-full rounded-md px-2.5 py-1.5 text-left text-sm text-gray-700 hover:bg-gray-100"
          >
            {name}
          </button>
        ))}
      </nav>
      <div className="min-w-0 space-y-8 rounded-lg bg-white p-4 shadow md:p-6">
        <section data-section="掃描與產生">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            掃描目錄（支援多個目錄，會遞迴掃描所有子資料夾）
          </label>
          <div className="space-y-2">
            <div className="flex flex-wrap gap-2">
              <input
                type="text"
                value={newDirectory}
                onChange={(e) => setNewDirectory(e.target.value)}
                onKeyPress={(e) => {
                  if (e.key === "Enter") {
                    void handleAddDirectory();
                  }
                }}
                placeholder="例如: C:/Videos 或 /Users/username/Videos"
                className="min-w-[12rem] flex-1 px-3 py-2 border border-gray-300 rounded-md"
              />
              <button
                type="button"
                onClick={() => void handlePickDirectory()}
                className="btn"
              >
                瀏覽…
              </button>
              <button
                onClick={handleAddDirectory}
                disabled={!newDirectory.trim()}
                className="btn"
              >
                添加
              </button>
            </div>
            {settings.scanDirectories.length > 0 && (
              <div className="space-y-1">
                {settings.scanDirectories.map((dir, index) => (
                  <div
                    key={index}
                    className="flex items-center justify-between px-3 py-2 bg-gray-50 rounded-md"
                  >
                    <span className="text-sm text-gray-700 flex-1 truncate mr-2">
                      {dir}
                    </span>
                    <button
                      onClick={() => handleRemoveDirectory(index)}
                      className="px-2 py-1 text-sm text-red-600 hover:text-red-800"
                    >
                      移除
                    </button>
                  </div>
                ))}
              </div>
            )}
            <button
              onClick={handleScan}
              disabled={
                scanning ||
                !!loadError ||
                settings.scanDirectories.length === 0
              }
              className="btn w-full"
            >
              {scanning
                ? scanPhashProgress && scanPhashProgress.total > 0
                  ? `掃描中 ${scanPhashProgress.completed}/${scanPhashProgress.total}`
                  : "掃描中..."
                : `掃描 ${settings.scanDirectories.length} 個目錄`}
            </button>
          </div>
          {scanning && format_scan_phash_progress(scanPhashProgress) && (
            <p className="mt-2 text-sm text-amber-800">
              {format_scan_phash_progress(scanPhashProgress)}
            </p>
          )}
          {scanResult && (
            <p
              className={`mt-2 text-sm ${
                scanResult.includes("失敗")
                  ? "text-red-500"
                  : "text-green-500"
              }`}
            >
              {scanResult}
            </p>
          )}
          <p className="mt-1 text-xs text-gray-500">
            可以添加多個目錄，系統會遞迴掃描每個目錄及其所有子資料夾。phash
            會分批寫入（預設每批 1 支，可用 IDAM_PHASH_BATCH_SIZE
            調整），中斷後重掃只補未寫入的檔。
          </p>

          <div className="mt-4 space-y-3 border border-gray-200 rounded-md p-4">
            <h3 className="text-sm font-semibold text-gray-900">
              掃描／產生選項
            </h3>
            <div className="flex flex-wrap gap-4 text-sm text-gray-800">
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={settings.scanComputePhash}
                  onChange={(e) =>
                    setSettings({
                      ...settings,
                      scanComputePhash: e.target.checked,
                    })
                  }
                />
                掃描時計算 phash
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={settings.scanGenerateCover}
                  onChange={(e) =>
                    setSettings({
                      ...settings,
                      scanGenerateCover: e.target.checked,
                    })
                  }
                />
                掃描時產生封面
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={settings.scanGenerateSprite}
                  onChange={(e) =>
                    setSettings({
                      ...settings,
                      scanGenerateSprite: e.target.checked,
                    })
                  }
                />
                掃描／流水線產生 sprite
              </label>
            </div>
            <div className="grid gap-3 sm:grid-cols-2 text-sm">
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  抽幀密度檔位
                </label>
                <select
                  value={settings.thumbnailDensity}
                  onChange={(e) =>
                    setSettings({
                      ...settings,
                      thumbnailDensity: parse_thumbnail_density(
                        e.target.value
                      ) as ThumbnailDensitySetting,
                    })
                  }
                  className="w-full px-3 py-2 border border-gray-300 rounded-md"
                >
                  {thumbnail_density_options.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label} · {opt.description}
                    </option>
                  ))}
                </select>
              </div>
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  最小剩餘磁碟空間（MB，0＝停用）
                </label>
                <NumberField
                  min={0}
                  max={1048576}
                  value={settings.minFreeDiskMb}
                  onNumber={(value) =>
                    setSettings({
                      ...settings,
                      minFreeDiskMb: clamp_min_free_disk_mb(value),
                    })
                  }
                  className="w-full px-3 py-2 border border-gray-300 rounded-md"
                />
              </div>
            </div>
            <div className="flex flex-wrap items-center gap-4 text-sm">
              <label className="inline-flex items-center gap-2">
                <input
                  type="radio"
                  name="scan-mode"
                  checked={!settings.scanForceRescan}
                  onChange={() =>
                    setSettings({ ...settings, scanForceRescan: false })
                  }
                />
                只掃新檔（預設）
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="radio"
                  name="scan-mode"
                  checked={settings.scanForceRescan}
                  onChange={() =>
                    setSettings({ ...settings, scanForceRescan: true })
                  }
                />
                強制重掃
              </label>
            </div>
            <div>
              <label className="block text-xs text-gray-600 mb-1">
                排除規則（每行一個；副檔名如 .part 或 glob 如 **/samples/**）
              </label>
              <textarea
                value={excludePatternsText}
                onChange={(e) => setExcludePatternsText(e.target.value)}
                rows={3}
                placeholder={".part\n.tmp\n**/samples/**\n*.sample.*"}
                className="w-full px-3 py-2 border border-gray-300 rounded-md text-sm font-mono"
              />
            </div>
          </div>

          <div className="mt-4 space-y-3 border border-gray-200 rounded-md p-4">
            <h3 className="text-sm font-semibold text-gray-900">
              事後重跑產生
            </h3>
            <p className="text-xs text-gray-500">
              只補算 phash／封面／sprite，不重跑刮削。可選只補缺失或強制重產。
            </p>
            <div className="flex flex-wrap gap-4 text-sm">
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={regenPhash}
                  onChange={(e) => setRegenPhash(e.target.checked)}
                />
                phash
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={regenCover}
                  onChange={(e) => setRegenCover(e.target.checked)}
                />
                封面
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={regenSprite}
                  onChange={(e) => setRegenSprite(e.target.checked)}
                />
                sprite
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={regenForce}
                  onChange={(e) => setRegenForce(e.target.checked)}
                />
                強制重產（已有也重跑）
              </label>
            </div>
            <button
              type="button"
              onClick={() => void handleRegenerateAssets()}
              disabled={regenBusy || !!loadError}
              className="btn"
            >
              {regenBusy ? "重跑中..." : "對媒體庫執行重跑"}
            </button>
            {regenMessage && (
              <p className="text-sm text-gray-700">{regenMessage}</p>
            )}
          </div>

          <div className="mt-4 space-y-3 border border-gray-200 rounded-md p-4">
            <h3 className="text-sm font-semibold text-gray-900">
              媒體資訊補齊（ffprobe）
            </h3>
            <p className="text-xs text-gray-500">
              對尚未探測或 mtime
              變更的列補跑時長／解析度／編碼。編碼分佈會區分尚未探測、探測失敗與無該流。
            </p>
            {format_codec_distribution_summary(codecDistribution) && (
              <p className="text-xs text-gray-700">
                {format_codec_distribution_summary(codecDistribution)}
              </p>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={() => void handleBackfillMediaInfo()}
                disabled={mediaBackfillBusy || !!loadError}
                className="btn"
              >
                {mediaBackfillBusy
                  ? mediaBackfillProgress && mediaBackfillProgress.total > 0
                    ? `補齊中 ${mediaBackfillProgress.completed}/${mediaBackfillProgress.total}`
                    : "補齊中..."
                  : "補齊媒體資訊"}
              </button>
              <button
                type="button"
                onClick={() => void handleCancelBackfillMediaInfo()}
                disabled={!mediaBackfillBusy}
                className="btn"
              >
                取消補齊
              </button>
              <button
                type="button"
                onClick={() => void refreshCodecDistribution()}
                className="px-3 py-2 text-sm bg-gray-200 rounded hover:bg-gray-300"
              >
                重新整理分佈
              </button>
            </div>
            {mediaBackfillBusy &&
              format_backfill_media_info_progress(mediaBackfillProgress) && (
                <p className="text-sm text-amber-800">
                  {format_backfill_media_info_progress(mediaBackfillProgress)}
                </p>
              )}
            {mediaBackfillMessage && (
              <p className="text-sm text-gray-700">{mediaBackfillMessage}</p>
            )}
          </div>
        </section>

        <section data-section="目錄監控">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            目錄監控 (Watcher)
          </label>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={handleStartWatcher}
              disabled={
                watcherBusy ||
                !!loadError ||
                (watcherStatus.running && !watcherStatus.problem) ||
                settings.scanDirectories.length === 0
              }
              className="btn"
            >
              {watcherBusy && !watcherStatus.running
                ? "啟動中..."
                : "開始監控"}
            </button>
            <button
              type="button"
              onClick={handleStopWatcher}
              disabled={watcherBusy || !watcherStatus.running}
              className="btn"
            >
              {watcherBusy && watcherStatus.running
                ? "停止中..."
                : "停止監控"}
            </button>
            <button
              type="button"
              onClick={refreshWatcherStatus}
              className="px-3 py-2 text-sm bg-gray-200 rounded hover:bg-gray-300"
            >
              重新整理狀態
            </button>
            <span
              className={`text-sm ${
                watcherStatus.running ? "text-emerald-600" : "text-gray-500"
              }`}
            >
              {watcherStatus.running
                ? `監控中 (${watcherStatus.watchedPaths.length})`
                : "未監控"}
            </span>
          </div>
          <label className="mt-3 flex items-center gap-2 text-sm text-gray-700">
            <input
              type="checkbox"
              checked={settings.watchOnStartup}
              onChange={(e) =>
                setSettings({ ...settings, watchOnStartup: e.target.checked })
              }
            />
            開啟程式時自動開始監控
          </label>
          <p className="mt-1 text-xs text-gray-500">
            每次開始監控時，會補處理沒有監控的期間新增的影片：入庫、刮削，再依輸出模板搬移，不會覆蓋既有檔案。第一次監控某個資料夾時，原本就在裡面的影片不會自動處理，一次超過
            50 部時也會先詢問。
          </p>
          {watcherStatus.problem && (
            <p role="alert" className="mt-2 text-sm text-red-600">
              {watcherStatus.problem}
            </p>
          )}
          {watcherStatus.waiting > 0 && (
            <div className="mt-2 space-y-2 rounded border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
              <p>
                監控資料夾裡有 {watcherStatus.waiting}{" "}
                部影片尚未入庫。要入庫並刮削嗎？檔案會留在原處，之後可在片庫用「預覽整理」確認再搬移，搬移後也能還原。
              </p>
              <div className="flex flex-wrap gap-2">
                <button
                  type="button"
                  onClick={() => void handleWaitingVideos(true)}
                  disabled={watcherBusy}
                  className="btn"
                >
                  入庫並刮削
                </button>
                <button
                  type="button"
                  onClick={() => void handleWaitingVideos(false)}
                  disabled={watcherBusy}
                  className="btn"
                >
                  不用處理
                </button>
              </div>
            </div>
          )}
          {watcherStatus.running && watcherStatus.watchedPaths.length > 0 && (
            <ul className="mt-2 space-y-1 text-xs text-gray-600">
              {watcherStatus.watchedPaths.map((dir) => (
                <li key={dir} className="truncate">
                  {dir}
                </li>
              ))}
            </ul>
          )}
          {watcherMessage && (
            <p className="mt-2 text-sm text-gray-700">{watcherMessage}</p>
          )}
          {queueMessage && (
            <p className="mt-1 text-sm text-gray-700">{queueMessage}</p>
          )}
          {queueStatus && (
            <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-gray-600">
              <span>
                佇列 concurrency={queueStatus.concurrency} pending=
                {queueStatus.pending} running={queueStatus.running} failed=
                {queueStatus.failed} succeeded={queueStatus.succeeded}
              </span>
              <button
                type="button"
                onClick={refreshQueueStatus}
                className="px-2 py-1 bg-gray-200 rounded hover:bg-gray-300"
              >
                重新整理佇列
              </button>
              {queueStatus.failed > 0 && (
                <button
                  type="button"
                  onClick={handleRetryFailed}
                  className="px-2 py-1 bg-amber-100 text-amber-900 rounded hover:bg-amber-200"
                >
                  重試失敗任務
                </button>
              )}
            </div>
          )}
          <div className="mt-3 space-y-3 border border-gray-100 rounded-md p-3">
            <h3 className="text-sm font-semibold text-gray-900">
              佇列並行度與重試
            </h3>
            <div className="flex flex-wrap items-end gap-4">
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  並行度（1–16）
                </label>
                <NumberField
                  min={1}
                  max={16}
                  value={settings.queueConcurrency}
                  onNumber={(value) =>
                    setSettings({
                      ...settings,
                      queueConcurrency: clamp_queue_concurrency(value),
                    })
                  }
                  className="w-24 px-3 py-2 border border-gray-300 rounded-md text-sm"
                />
              </div>
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  最大重試次數（1–10）
                </label>
                <NumberField
                  min={1}
                  max={10}
                  value={settings.queueMaxAttempts}
                  onNumber={(value) =>
                    setSettings({
                      ...settings,
                      queueMaxAttempts: clamp_queue_max_attempts(value),
                    })
                  }
                  className="w-24 px-3 py-2 border border-gray-300 rounded-md text-sm"
                />
              </div>
            </div>
            {queueConcurrencyEnvOverride !== null && (
              <p className="text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
                並行度正由環境變數覆寫：有效值 = {effectiveQueueConcurrency}
                （env={queueConcurrencyEnvOverride}；Settings 儲存值仍為{" "}
                {settings.queueConcurrency}）
              </p>
            )}
            {queueMaxAttemptsEnvOverride !== null && (
              <p className="text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
                重試上限正由環境變數覆寫：有效值 = {effectiveQueueMaxAttempts}
                （env={queueMaxAttemptsEnvOverride}；Settings 儲存值仍為{" "}
                {settings.queueMaxAttempts}）
              </p>
            )}
            <p className="text-xs text-gray-500">
              儲存後會套用到任務佇列。環境變數 IDAM_QUEUE_CONCURRENCY／
              IDAM_QUEUE_MAX_ATTEMPTS 優先覆寫設定值。
            </p>
          </div>
          <p className="mt-1 text-xs text-gray-500">
            偵測 Created / Moved 影片後會入庫，並將 phash／刮削→模板搬運→預覽
            送入背景任務佇列（事件：watcher-file-detected /
            watcher-pipeline-progress /
            task-queue-progress）。同檔序列。測試可用
            IDAM_PIPELINE_DISABLE、IDAM_PIPELINE_SKIP_SCRAPE、
            IDAM_PIPELINE_SKIP_MOVE、IDAM_PIPELINE_SKIP_PREVIEW 跳過步驟。
          </p>
        </section>

        <section data-section="刮削來源">
          <h3 className="text-base font-semibold text-gray-900 mb-2">
            刮削來源、金鑰與優先序
          </h3>
          <p className="mb-3 text-xs text-gray-500">
            可單獨開關
            AVDC／StashDB／ThePornDB，以上下移動調整優先序，並設定請求間隔。
            金鑰只存本機
            settings.json；後端不會把明文金鑰回傳前端，輸入框為密碼型，
            留空代表維持現有金鑰，可用「清除金鑰」刪除。429／單一來源失敗會降級下一來源。
            ThePornDB 僅官方 REST（Bearer）；StashDB 為官方 GraphQL＋ApiKey。
          </p>

          <div className="mb-4 border border-gray-200 rounded-md p-3">
            <p className="text-sm font-medium text-gray-800 mb-2">
              優先序（上移／下移）
            </p>
            <ol className="space-y-2">
              {ordered_scrape_source_keys(settings).map((key, index) => (
                <li
                  key={key}
                  className="flex flex-wrap items-center gap-2 text-sm"
                >
                  <span className="w-6 text-gray-500">{index + 1}.</span>
                  <span className="min-w-[7rem] font-medium text-gray-900">
                    {scrape_source_labels[key]}
                  </span>
                  <button
                    type="button"
                    onClick={() => handleMoveScrapeSource(key, "up")}
                    disabled={index === 0}
                    className="px-2 py-1 text-xs bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-40"
                  >
                    上移
                  </button>
                  <button
                    type="button"
                    onClick={() => handleMoveScrapeSource(key, "down")}
                    disabled={
                      index ===
                      ordered_scrape_source_keys(settings).length - 1
                    }
                    className="px-2 py-1 text-xs bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-40"
                  >
                    下移
                  </button>
                </li>
              ))}
            </ol>
          </div>

          <div className="space-y-4 border border-gray-200 rounded-md p-4">
            <div>
              <div className="flex flex-wrap items-center gap-3 mb-2">
                <label className="inline-flex items-center gap-2 text-sm font-medium text-gray-800">
                  <input
                    type="checkbox"
                    checked={settings.avdcSource.enabled}
                    onChange={(e) =>
                      setSettings({
                        ...settings,
                        avdcSource: {
                          ...settings.avdcSource,
                          enabled: e.target.checked,
                        },
                      })
                    }
                  />
                  AV_Data_Capture
                </label>
                <label className="text-xs text-gray-600">
                  間隔 ms
                  <NumberField
                    min={0}
                    max={60000}
                    value={settings.avdcSource.requestIntervalMs}
                    onNumber={(value) =>
                      setSettings({
                        ...settings,
                        avdcSource: {
                          ...settings.avdcSource,
                          requestIntervalMs: Math.max(
                            0,
                            Math.min(60000, value)
                          ),
                        },
                      })
                    }
                    className="ml-1 w-24 px-2 py-1 border border-gray-300 rounded"
                  />
                </label>
                <button
                  type="button"
                  onClick={() => void handleTestConnectivity()}
                  disabled={connectivityBusy}
                  className="px-2 py-1 text-xs bg-teal-50 text-teal-800 rounded hover:bg-teal-100 disabled:opacity-50"
                >
                  連線測試
                </button>
              </div>
              <div className="flex flex-wrap gap-2">
                <input
                  type="text"
                  value={settings.avdcPath}
                  onChange={(e) =>
                    setSettings({ ...settings, avdcPath: e.target.value })
                  }
                  placeholder="例如: C:/AV_Data_Capture/AV_Data_Capture.py"
                  className="min-w-[12rem] flex-1 px-3 py-2 border border-gray-300 rounded-md"
                />
                <button
                  type="button"
                  onClick={() => void handlePickAvdc()}
                  className="btn"
                >
                  瀏覽…
                </button>
              </div>
              <p className="mt-1 text-xs text-gray-500">
                AV_Data_Capture Python 腳本完整路徑
                {connectivity ? ` · ${connectivity.avdc.message}` : ""}
              </p>
            </div>

            <div className="border-t border-gray-100 pt-4">
              <div className="flex flex-wrap items-center gap-3 mb-2">
                <label className="inline-flex items-center gap-2 text-sm font-medium text-gray-800">
                  <input
                    type="checkbox"
                    checked={settings.stashdbSource.enabled}
                    onChange={(e) =>
                      setSettings({
                        ...settings,
                        stashdbSource: {
                          ...settings.stashdbSource,
                          enabled: e.target.checked,
                        },
                      })
                    }
                  />
                  StashDB
                </label>
                <label className="text-xs text-gray-600">
                  間隔 ms
                  <NumberField
                    min={0}
                    max={60000}
                    value={settings.stashdbSource.requestIntervalMs}
                    onNumber={(value) =>
                      setSettings({
                        ...settings,
                        stashdbSource: {
                          ...settings.stashdbSource,
                          requestIntervalMs: Math.max(
                            0,
                            Math.min(60000, value)
                          ),
                        },
                      })
                    }
                    className="ml-1 w-24 px-2 py-1 border border-gray-300 rounded"
                  />
                </label>
                <button
                  type="button"
                  onClick={() => void handleTestConnectivity()}
                  disabled={connectivityBusy}
                  className="px-2 py-1 text-xs bg-teal-50 text-teal-800 rounded hover:bg-teal-100 disabled:opacity-50"
                >
                  連線測試
                </button>
              </div>
              <label className="block text-xs text-gray-600 mb-1">
                GraphQL URL
              </label>
              <input
                type="text"
                value={settings.stashdbUrl}
                onChange={(e) =>
                  setSettings({ ...settings, stashdbUrl: e.target.value })
                }
                placeholder="https://stashdb.org/graphql"
                className="w-full px-3 py-2 border border-gray-300 rounded-md mb-2"
              />
              {theporndb_url_insecure_scheme_warning(settings.stashdbUrl) && (
                <p className="mb-2 text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
                  StashDB URL 未使用 https，API key 可能以明文傳送
                </p>
              )}
              <div className="flex flex-wrap items-center gap-2 mb-1">
                <label className="block text-xs text-gray-600">API key</label>
                <span className="text-xs text-gray-500">
                  {secret_status_label(hasStashdbApiKey)}
                </span>
                <button
                  type="button"
                  onClick={() => void handleClearStashdbApiKey()}
                  disabled={saving || !hasStashdbApiKey}
                  className="px-2 py-0.5 text-xs bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-40"
                >
                  清除金鑰
                </button>
              </div>
              <input
                type="password"
                autoComplete="off"
                value={settings.stashdbApiKey}
                onChange={(e) =>
                  setSettings({ ...settings, stashdbApiKey: e.target.value })
                }
                placeholder="留空則維持現有金鑰"
                className="w-full px-3 py-2 border border-gray-300 rounded-md"
              />
              <p className="mt-1 text-xs text-gray-500">
                官方 GraphQL 以 ApiKey header 認證
                {connectivity ? ` · ${connectivity.stashdb.message}` : ""}
              </p>
            </div>

            <div className="border-t border-gray-100 pt-4">
              <div className="flex flex-wrap items-center gap-3 mb-2">
                <label className="inline-flex items-center gap-2 text-sm font-medium text-gray-800">
                  <input
                    type="checkbox"
                    checked={settings.theporndbSource.enabled}
                    onChange={(e) =>
                      setSettings({
                        ...settings,
                        theporndbSource: {
                          ...settings.theporndbSource,
                          enabled: e.target.checked,
                        },
                      })
                    }
                  />
                  ThePornDB
                </label>
                <label className="text-xs text-gray-600">
                  間隔 ms
                  <NumberField
                    min={0}
                    max={60000}
                    value={settings.theporndbSource.requestIntervalMs}
                    onNumber={(value) =>
                      setSettings({
                        ...settings,
                        theporndbSource: {
                          ...settings.theporndbSource,
                          requestIntervalMs: Math.max(
                            0,
                            Math.min(60000, value)
                          ),
                        },
                      })
                    }
                    className="ml-1 w-24 px-2 py-1 border border-gray-300 rounded"
                  />
                </label>
                <button
                  type="button"
                  onClick={() => void handleTestConnectivity()}
                  disabled={connectivityBusy}
                  className="px-2 py-1 text-xs bg-teal-50 text-teal-800 rounded hover:bg-teal-100 disabled:opacity-50"
                >
                  連線測試
                </button>
              </div>
              <label className="block text-xs text-gray-600 mb-1">
                REST URL
              </label>
              <input
                type="text"
                value={settings.theporndbUrl}
                onChange={(e) =>
                  setSettings({ ...settings, theporndbUrl: e.target.value })
                }
                placeholder="https://api.theporndb.net"
                className="w-full px-3 py-2 border border-gray-300 rounded-md mb-2"
              />
              {theporndb_url_scheme_warning && (
                <p className="mb-2 text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
                  {theporndb_url_scheme_warning}
                  （本機 localhost／127.0.0.1／::1 測試除外）
                </p>
              )}
              <div className="flex flex-wrap items-center gap-2 mb-1">
                <label className="block text-xs text-gray-600">
                  Bearer token
                </label>
                <span className="text-xs text-gray-500">
                  {secret_status_label(hasTheporndbApiToken)}
                </span>
                <button
                  type="button"
                  onClick={() => void handleClearTheporndbApiToken()}
                  disabled={saving || !hasTheporndbApiToken}
                  className="px-2 py-0.5 text-xs bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-40"
                >
                  清除金鑰
                </button>
              </div>
              <input
                type="password"
                autoComplete="off"
                value={settings.theporndbApiToken}
                onChange={(e) =>
                  setSettings({
                    ...settings,
                    theporndbApiToken: e.target.value,
                  })
                }
                placeholder="留空則維持現有金鑰"
                className="w-full px-3 py-2 border border-gray-300 rounded-md"
              />
              <p className="mt-1 text-xs text-gray-500">
                僅官方 REST（含 /jav）；不做 HTML 抓取
                {connectivity ? ` · ${connectivity.theporndb.message}` : ""}
              </p>
            </div>
          </div>
        </section>

        <section data-section="番號規則">
          <NumberRulesPanel
            rules={settings.numberRules}
            onChange={(numberRules) =>
              setSettings({ ...settings, numberRules })
            }
          />
        </section>

        <section data-section="新作檢查">
          <h3 className="mb-2 text-base font-semibold text-gray-900">
            新作檢查
          </h3>
          <label className="flex items-center gap-2 text-sm text-gray-700">
            <input
              type="checkbox"
              checked={settings.followCheckDaily}
              onChange={(e) =>
                setSettings({ ...settings, followCheckDaily: e.target.checked })
              }
            />
            每天自動檢查追蹤對象的新作
          </label>
          <p className="mt-1 text-xs text-gray-500">
            程式開啟時才會檢查，並把追蹤對象的 ID 傳到它的來源
            （StashDB 或 ThePornDB）、讀取你加入的 RSS 網址。只列出新作，不會下載影片。
          </p>
        </section>

        <section data-section="線上字幕">
          <h3 className="mb-2 text-base font-semibold text-gray-900">
            線上字幕
          </h3>
          <label className="flex items-center gap-2 text-sm text-gray-700">
            <input
              type="checkbox"
              checked={settings.subtitlecatEnabled}
              onChange={(e) =>
                setSettings({
                  ...settings,
                  subtitlecatEnabled: e.target.checked,
                })
              }
            />
            播放時可以到 SubtitleCat 找字幕
          </label>
          <p className="mt-1 text-xs text-gray-500">
            按下「線上找字幕」時，才會把影片的番號傳到
            subtitlecat.com。字幕可能為機器翻譯。
          </p>
        </section>

        <section data-section="輸出位置">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            整理輸出根目錄
          </label>
          <div className="flex flex-wrap gap-2">
            <input
              type="text"
              value={settings.organizeOutputRoot}
              onChange={(e) =>
                setSettings({
                  ...settings,
                  organizeOutputRoot: e.target.value,
                })
              }
              placeholder="例如: H:/Library 或 /media/library"
              className="min-w-[12rem] flex-1 px-3 py-2 border border-gray-300 rounded-md"
            />
            <button
              type="button"
              onClick={() => void handlePickOrganizeRoot()}
              className="btn"
            >
              瀏覽…
            </button>
            <button
              type="button"
              onClick={handleClearOrganizeRoot}
              disabled={!settings.organizeOutputRoot.trim()}
              className="px-4 py-2 bg-gray-200 text-gray-700 rounded hover:bg-gray-300 disabled:bg-gray-100 disabled:text-gray-400"
            >
              清除
            </button>
          </div>
          <p className="mt-1 text-xs text-gray-500">
            相對輸出模板會接到此絕對根目錄，同一片商只會有一個子資料夾。留空則維持舊行為（以來源檔父目錄為基準）。絕對路徑模板不受此設定影響。
          </p>
        </section>

        <section data-section="排除路徑">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            整理排除路徑
          </label>
          <div className="space-y-2">
            <div className="flex flex-wrap gap-2">
              <input
                type="text"
                value={newExcludePath}
                onChange={(e) => setNewExcludePath(e.target.value)}
                onKeyPress={(e) => {
                  if (e.key === "Enter") {
                    void handleAddExcludePath();
                  }
                }}
                placeholder="例如: H:/DL/遊戲"
                className="min-w-[12rem] flex-1 px-3 py-2 border border-gray-300 rounded-md"
              />
              <button
                type="button"
                onClick={() => void handlePickExcludePath()}
                className="btn"
              >
                瀏覽…
              </button>
              <button
                type="button"
                onClick={() => void handleAddExcludePath()}
                disabled={!newExcludePath.trim()}
                className="btn"
              >
                添加
              </button>
            </div>
            {settings.organizeExcludePaths.length > 0 && (
              <div className="space-y-1">
                {settings.organizeExcludePaths.map((dir, index) => (
                  <div
                    key={`${dir}-${index}`}
                    className="flex items-center justify-between px-3 py-2 bg-gray-50 rounded-md"
                  >
                    <span className="text-sm text-gray-700 flex-1 truncate mr-2">
                      {dir}
                    </span>
                    <button
                      type="button"
                      onClick={() => handleRemoveExcludePath(index)}
                      className="px-2 py-1 text-sm text-red-600 hover:text-red-800"
                    >
                      移除
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
          <p className="mt-1 text-xs text-gray-500">
            排除路徑下的檔案不會出現在整理預覽，也不會進入一鍵整理。
          </p>
        </section>

        <section data-section="輸出模板">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            輸出模板 (Handlebars)
          </label>
          <input
            type="text"
            value={settings.outputTemplate}
            onChange={(e) =>
              setSettings({ ...settings, outputTemplate: e.target.value })
            }
            placeholder="{{studio}}/{{date}}_{{title}}.{{ext}}"
            className="w-full px-3 py-2 border border-gray-300 rounded-md"
          />
          <p className="mt-1 text-xs text-gray-500">
            Handlebars 變數: studio date title number filename ext actor。
            Helpers: upper lower titlecase truncate default format_date
            sanitize／path_safe。相對路徑以整理輸出根目錄為基準（未設定時以來源檔父目錄）；搬回監控樹內時會抑制
            notify
            重入並略過已刮削檔。目的地已存在時會暫停並在影片庫選擇加後綴／跳過／覆蓋。
          </p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={templatePreviewBusy}
              onClick={() => {
                void (async () => {
                  try {
                    setTemplatePreviewBusy(true);
                    setTemplatePreviewError(null);
                    const base =
                      settings.organizeOutputRoot.trim() ||
                      settings.scanDirectories[0]?.trim() ||
                      "/library";
                    const result = await previewOutputTemplate(
                      settings.outputTemplate,
                      base
                    );
                    setTemplatePreview(result.renderedPath);
                  } catch (err) {
                    setTemplatePreview(null);
                    setTemplatePreviewError(
                      err instanceof Error ? err.message : String(err)
                    );
                  } finally {
                    setTemplatePreviewBusy(false);
                  }
                })();
              }}
              className="btn"
            >
              {templatePreviewBusy ? "預覽中…" : "預覽範例路徑"}
            </button>
            <span className="text-xs text-gray-500">
              範例：StudioX / 2024-01-02 / Sample Title / ABC-123 / Alice
            </span>
          </div>
          {templatePreview && (
            <p
              className="mt-2 text-sm text-emerald-800 break-all font-mono bg-emerald-50 px-2 py-1 rounded"
              title={templatePreview}
            >
              {templatePreview}
            </p>
          )}
          {templatePreviewError && (
            <p className="mt-2 text-sm text-red-600">
              {templatePreviewError}
            </p>
          )}
        </section>

        <section data-section="介面預設">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            介面預設（片庫）
          </label>
          <p className="mb-3 text-xs text-gray-500">
            當使用者尚未在瀏覽器覆寫檢視模式（localStorage），或網址未指定
            pageSize 時，套用以下預設值。
          </p>
          <div className="flex flex-wrap items-end gap-4">
            <div>
              <label className="block text-xs text-gray-600 mb-1">
                預設檢視
              </label>
              <select
                value={settings.defaultLibraryView}
                onChange={(e) =>
                  setSettings((prev) => ({
                    ...prev,
                    defaultLibraryView: parse_default_library_view(
                      e.target.value
                    ) as LibraryViewSetting,
                  }))
                }
                className="px-3 py-2 border border-gray-300 rounded-md text-sm"
              >
                {library_view_setting_options.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className="block text-xs text-gray-600 mb-1">
                預設每頁筆數
              </label>
              <select
                value={
                  library_page_size_options.includes(settings.defaultPageSize)
                    ? settings.defaultPageSize
                    : settings.defaultPageSize
                }
                onChange={(e) =>
                  setSettings((prev) => ({
                    ...prev,
                    defaultPageSize: clamp_default_page_size(
                      Number(e.target.value),
                      default_settings.defaultPageSize
                    ),
                  }))
                }
                className="px-3 py-2 border border-gray-300 rounded-md text-sm"
              >
                {library_page_size_options.map((size) => (
                  <option key={size} value={size}>
                    {size}
                  </option>
                ))}
                {!library_page_size_options.includes(
                  settings.defaultPageSize
                ) && (
                  <option value={settings.defaultPageSize}>
                    {settings.defaultPageSize}（自訂）
                  </option>
                )}
              </select>
            </div>
          </div>
        </section>

        <section data-section="日誌">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            日誌
          </label>
          <p className="mb-3 text-xs text-gray-500">
            控制應用程式日誌等級；啟用寫檔時會寫入應用資料目錄下的
            logs/intelligent-dam.log（超過約 5MB 會輪替），不會寫入 API key
            等敏感資訊。
          </p>
          <div className="flex flex-wrap items-end gap-4">
            <div>
              <label className="block text-xs text-gray-600 mb-1">
                日誌等級
              </label>
              <select
                value={settings.logLevel}
                onChange={(e) =>
                  setSettings((prev) => ({
                    ...prev,
                    logLevel: parse_app_log_level(
                      e.target.value
                    ) as AppLogLevelSetting,
                  }))
                }
                className="px-3 py-2 border border-gray-300 rounded-md text-sm"
              >
                {app_log_level_options.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
            <label className="flex items-center gap-2 text-sm text-gray-700 pb-2">
              <input
                type="checkbox"
                checked={settings.logToFile}
                onChange={(e) =>
                  setSettings((prev) => ({
                    ...prev,
                    logToFile: e.target.checked,
                  }))
                }
              />
              將日誌寫入檔案
            </label>
          </div>
          {errorReportsAvailable && (
            <>
              <label className="mt-3 flex items-center gap-2 text-sm text-gray-700">
                <input
                  type="checkbox"
                  checked={settings.errorReportsEnabled}
                  onChange={(e) =>
                    setSettings((prev) => ({
                      ...prev,
                      errorReportsEnabled: e.target.checked,
                    }))
                  }
                />
                發生錯誤時自動回報給開發者
              </label>
              <p className="mt-1 text-xs text-gray-500">
                透過 Sentry
                傳送程式版本、作業系統、錯誤類別與程式自己的錯誤文字。不含檔案路徑、檔名、片名與名稱；連線時
                Sentry 會看到你的 IP 位址。
              </p>
            </>
          )}
        </section>

        <section data-section="重複判定">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            Near-phash 疑似重複閾值（Hamming）
          </label>
          <input
            type="number"
            min={0}
            max={32}
            value={nearPhashDraft}
            onChange={(e) => {
              const raw = e.target.value;
              setNearPhashDraft(raw);
              if (raw.trim() === "") {
                return;
              }
              const n = Number(raw);
              if (!Number.isFinite(n)) {
                return;
              }
              const clamped = Math.min(32, Math.max(0, Math.trunc(n)));
              setSettings({ ...settings, nearPhashMaxDistance: clamped });
            }}
            onBlur={() => {
              if (nearPhashDraft.trim() === "") {
                setNearPhashDraft(String(settings.nearPhashMaxDistance));
                return;
              }
              const n = Number(nearPhashDraft);
              if (!Number.isFinite(n)) {
                setNearPhashDraft(String(settings.nearPhashMaxDistance));
                return;
              }
              const clamped = Math.min(32, Math.max(0, Math.trunc(n)));
              setNearPhashDraft(String(clamped));
              setSettings({ ...settings, nearPhashMaxDistance: clamped });
            }}
            className="w-32 px-3 py-2 border border-gray-300 rounded-md"
          />
          <p className="mt-1 text-xs text-gray-500">
            預設 4。距離 0（完全相同
            phash）仍自動略過；1～閾值標為「疑似重複」
            不自動處理，需在瀏覽器確認或忽略。清空輸入不會變成 0，失焦後還原。
            環境變數 IDAM_NEAR_PHASH_MAX_DISTANCE 可覆寫（上限 32）。
          </p>
          {nearPhashEnvOverride !== null && (
            <p className="mt-1 text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
              目前由環境變數覆寫：有效閾值 = {effectiveNearPhash}
              （env={nearPhashEnvOverride}；Settings 儲存值仍為{" "}
              {settings.nearPhashMaxDistance}）
            </p>
          )}
        </section>

        <section data-section="重複檔紀錄">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            已確認重複墓碑（可移除）
          </label>
          <p className="mb-2 text-xs text-gray-500">
            確認重複後會依路徑＋大小（與
            phash）永久略過再匯入。同路徑但大小不同
            會自動清除墓碑。可在此手動移除。
          </p>
          {tombstoneMessage && (
            <p className="mb-2 text-xs text-amber-800 bg-amber-50 border border-amber-200 rounded px-2 py-1">
              {tombstoneMessage}
            </p>
          )}
          {tombstones.length === 0 ? (
            <p className="text-sm text-gray-400">目前沒有墓碑</p>
          ) : (
            <ul className="space-y-2 max-h-48 overflow-y-auto border border-gray-200 rounded-md p-2">
              {tombstones.map((t) => (
                <li
                  key={t.id}
                  className="flex items-start justify-between gap-2 text-sm"
                >
                  <div className="min-w-0 break-all">
                    <div className="font-mono text-xs">{t.path}</div>
                    <div className="text-xs text-gray-500">
                      size={t.size ?? "—"} · phash={t.phash ?? "—"}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => void handleRemoveTombstone(t.id)}
                    disabled={tombstoneBusyId === t.id}
                    className="shrink-0 px-2 py-1 text-xs text-red-700 border border-red-300 rounded hover:bg-red-50 disabled:opacity-50"
                  >
                    {tombstoneBusyId === t.id ? "…" : "移除"}
                  </button>
                </li>
              ))}
            </ul>
          )}
          <button
            type="button"
            onClick={() => void refreshTombstones()}
            className="mt-2 text-xs text-teal-700 underline"
          >
            重新整理墓碑列表
          </button>
        </section>

        <section data-section="連線測試">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            連線／可用性測試
          </label>
          <div className="flex flex-wrap items-center gap-2 mb-3">
            <button
              type="button"
              onClick={() => void handleTestConnectivity()}
              disabled={connectivityBusy}
              className="btn whitespace-normal"
            >
              {connectivityBusy
                ? "測試中..."
                : "測試 FFmpeg／AVDC／StashDB／ThePornDB"}
            </button>
            <button
              type="button"
              onClick={checkFFmpeg}
              className="px-3 py-1 text-sm bg-gray-200 rounded hover:bg-gray-300"
            >
              僅檢查 FFmpeg
            </button>
          </div>
          {connectivity?.scrapeOrder &&
            connectivity.scrapeOrder.length > 0 && (
              <p className="mb-2 text-xs text-gray-600">
                目前啟用來源順序: {connectivity.scrapeOrder.join(" → ")}
              </p>
            )}
          <ul className="space-y-2 text-sm">
            <li className="flex items-start gap-2">
              <span
                className={
                  ffmpegAvailable === null
                    ? "text-gray-500"
                    : ffmpegAvailable
                      ? "text-green-600"
                      : "text-red-600"
                }
              >
                {ffmpegAvailable === null
                  ? "FFmpeg: 檢查中..."
                  : ffmpegAvailable
                    ? "✓ FFmpeg"
                    : "✗ FFmpeg"}
              </span>
              <span className="text-gray-600">
                {connectivity?.ffmpeg.message ||
                  (ffmpegAvailable
                    ? "已安裝並可用"
                    : ffmpegAvailable === false
                      ? "未安裝或不可用"
                      : "")}
              </span>
            </li>
            <li className="flex items-start gap-2">
              <span
                className={
                  connectivity == null
                    ? "text-gray-500"
                    : connectivity.avdc.ok
                      ? "text-green-600"
                      : "text-red-600"
                }
              >
                {connectivity == null
                  ? "AVDC: 尚未測試"
                  : connectivity.avdc.ok
                    ? "✓ AVDC"
                    : "✗ AVDC"}
              </span>
              <span className="text-gray-600">
                {connectivity?.avdc.message || "按上方按鈕測試腳本路徑"}
              </span>
            </li>
            <li className="flex items-start gap-2">
              <span
                className={
                  connectivity == null
                    ? "text-gray-500"
                    : connectivity.stashdb.ok
                      ? "text-green-600"
                      : "text-red-600"
                }
              >
                {connectivity == null
                  ? "StashDB: 尚未測試"
                  : connectivity.stashdb.ok
                    ? "✓ StashDB"
                    : "✗ StashDB"}
              </span>
              <span className="text-gray-600">
                {connectivity?.stashdb.message ||
                  "按上方按鈕測試 URL／ApiKey"}
              </span>
            </li>
            <li className="flex items-start gap-2">
              <span
                className={
                  connectivity == null
                    ? "text-gray-500"
                    : connectivity.theporndb.ok
                      ? "text-green-600"
                      : "text-red-600"
                }
              >
                {connectivity == null
                  ? "ThePornDB: 尚未測試"
                  : connectivity.theporndb.ok
                    ? "✓ ThePornDB"
                    : "✗ ThePornDB"}
              </span>
              <span className="text-gray-600">
                {connectivity?.theporndb.message ||
                  "按上方按鈕測試 URL／Bearer token"}
              </span>
            </li>
          </ul>
        </section>

        <section data-section="消失檔案">
          <label className="block text-base font-semibold text-gray-900 mb-2">
            消失檔案對帳
          </label>
          <p className="mb-3 text-xs text-gray-500">
            兩段式流程：先唯讀檢查（不改資料庫、不刪檔），確認後再清理孤兒快取；含個人資料的列只會標成
            missing 並保留，檔案再出現時可依 size／phash 自動接回。
          </p>
          <div className="space-y-3">
            <div className="flex flex-wrap gap-2">
              <button
                type="button"
                onClick={() => void handleCheckMissingFiles()}
                disabled={missingBusy || !!loadError}
                className="btn"
              >
                {missingBusy ? "處理中..." : "檢查消失檔案"}
              </button>
              <button
                type="button"
                onClick={() => void handleCleanupMissingFiles()}
                disabled={missingBusy || !!loadError || !missingReport}
                className="btn text-red-700"
              >
                確認後清理
              </button>
            </div>

            {missingReport && (
              <div className="space-y-2 text-sm border border-gray-200 rounded-md p-3 bg-gray-50">
                <div className="font-medium text-gray-700">檢查預覽</div>
                <ul className="text-xs text-gray-600 space-y-1">
                  <li>
                    含個人資料（將標 missing 並保留）：
                    {missingReport.summary.missingWithPersonalDataCount} 筆
                  </li>
                  <li>
                    無個人資料：
                    {missingReport.summary.missingWithoutPersonalDataCount} 筆
                  </li>
                  <li>
                    孤兒快取：{missingReport.summary.orphanCacheCount} 個（約{" "}
                    {format_orphan_cache_bytes(
                      missingReport.summary.orphanCacheBytes
                    )}
                    ）
                  </li>
                </ul>

                <label className="flex items-start gap-2 text-xs text-gray-700">
                  <input
                    type="checkbox"
                    className="mt-0.5"
                    checked={missingCleanupOptions.deleteOrphanCache}
                    onChange={(e) =>
                      setMissingCleanupOptions((prev) => ({
                        ...prev,
                        deleteOrphanCache: e.target.checked,
                      }))
                    }
                  />
                  <span>
                    刪除孤兒 sprite／VTT／縮圖快取（
                    {missingReport.summary.orphanCacheCount} 個）
                  </span>
                </label>
                <label className="flex items-start gap-2 text-xs text-gray-700">
                  <input
                    type="checkbox"
                    className="mt-0.5"
                    checked={
                      missingCleanupOptions.deleteRowsWithoutPersonalData
                    }
                    onChange={(e) =>
                      setMissingCleanupOptions((prev) => ({
                        ...prev,
                        deleteRowsWithoutPersonalData: e.target.checked,
                      }))
                    }
                  />
                  <span>
                    刪除無個人資料的消失檔案列（
                    {
                      missingReport.summary.missingWithoutPersonalDataCount
                    }{" "}
                    筆；預設關閉，較安全）
                  </span>
                </label>

                {(missingReport.missingWithPersonalData.length > 0 ||
                  missingReport.missingWithoutPersonalData.length > 0) && (
                  <div className="max-h-40 overflow-y-auto border border-gray-200 rounded p-2 bg-white">
                    <div className="text-xs font-medium text-gray-600 mb-1">
                      消失檔案清單（預覽）
                    </div>
                    <ul className="space-y-1 font-mono text-[11px] text-gray-700">
                      {missingReport.missingWithPersonalData.map((row) => (
                        <li key={`p-${row.fileId}`} className="break-all">
                          [保留] #{row.fileId} {row.path}
                        </li>
                      ))}
                      {missingReport.missingWithoutPersonalData.map((row) => (
                        <li key={`e-${row.fileId}`} className="break-all">
                          [無個資] #{row.fileId} {row.path}
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            )}

            {missingMessage && (
              <p className="text-sm text-gray-700 bg-gray-50 border border-gray-200 rounded px-3 py-2">
                {missingMessage}
              </p>
            )}
          </div>
        </section>

        <section
          data-section="備份與還原"
          data-restore-shown={restoreShown || undefined}
        >
          <label className="block text-base font-semibold text-gray-900 mb-2">
            資料庫備份與還原
          </label>
          <p className="mb-3 text-xs text-gray-500">
            使用 SQLite 線上備份
            API，執行中不會鎖死應用程式。還原前，以及新版程式升級資料庫前，都會先自動備份目前資料庫；這兩種備份不會自動刪除。
          </p>
          <div className="space-y-3">
            <div>
              <label className="block text-xs text-gray-600 mb-1">
                備份資料夾（空白則使用應用資料目錄下的 backups/）
              </label>
              <div className="flex flex-wrap gap-2">
                <input
                  type="text"
                  value={settings.backupDir}
                  onChange={(e) =>
                    setSettings((prev) => ({
                      ...prev,
                      backupDir: e.target.value,
                    }))
                  }
                  placeholder={resolvedBackupDir || "預設 backups/"}
                  className="min-w-[12rem] flex-1 px-3 py-2 border border-gray-300 rounded-md text-sm"
                />
                <button
                  type="button"
                  onClick={() => void handlePickBackupDir()}
                  className="btn"
                >
                  瀏覽…
                </button>
              </div>
              {resolvedBackupDir && (
                <p className="mt-1 text-xs text-gray-500 truncate">
                  目前解析路徑：{resolvedBackupDir}
                </p>
              )}
            </div>

            <div className="flex flex-wrap items-end gap-4">
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  保留份數（最新 N 份）
                </label>
                <NumberField
                  min={1}
                  value={settings.backupRetentionCount}
                  onNumber={(value) =>
                    setSettings((prev) => ({
                      ...prev,
                      backupRetentionCount: clamp_backup_retention_count(value),
                    }))
                  }
                  className="w-28 px-3 py-2 border border-gray-300 rounded-md text-sm"
                />
              </div>
              <div>
                <label className="block text-xs text-gray-600 mb-1">
                  自動備份排程
                </label>
                <select
                  value={settings.backupSchedule}
                  onChange={(e) =>
                    setSettings((prev) => ({
                      ...prev,
                      backupSchedule: e.target.value as BackupSchedule,
                    }))
                  }
                  className="px-3 py-2 border border-gray-300 rounded-md text-sm"
                >
                  {backup_schedule_options.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>
              <button
                type="button"
                onClick={() => void handleCreateBackup()}
                disabled={backupBusy || !!loadError}
                className="btn"
              >
                {backupBusy ? "備份中..." : "立即備份"}
              </button>
              <button
                type="button"
                onClick={() => void refreshBackups()}
                className="px-3 py-2 text-sm bg-gray-200 rounded hover:bg-gray-300"
              >
                重新整理清單
              </button>
            </div>

            {backupMessage && (
              <p className="text-sm text-gray-700 bg-gray-50 border border-gray-200 rounded px-3 py-2">
                {backupMessage}
              </p>
            )}

            <div>
              <div className="text-xs font-medium text-gray-600 mb-1">
                備份清單
              </div>
              {backups.length === 0 ? (
                <p className="text-sm text-gray-400">尚無備份檔</p>
              ) : (
                <ul className="space-y-2 max-h-56 overflow-y-auto border border-gray-200 rounded-md p-2">
                  {backups.map((row) => (
                    <li
                      key={row.path}
                      className="flex items-start justify-between gap-2 text-sm"
                    >
                      <div className="min-w-0 break-all">
                        <div className="font-mono text-xs">
                          {row.fileName}
                        </div>
                        <div className="text-xs text-gray-500">
                          {format_backup_modified_at(row.modifiedAtMs)} ·{" "}
                          {format_backup_size(row.sizeBytes)}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() =>
                          void handleRestoreBackup(row.path, row.fileName)
                        }
                        disabled={!!restoreBusyPath || backupBusy}
                        className="shrink-0 px-2 py-1 text-xs text-amber-900 border border-amber-300 rounded hover:bg-amber-50 disabled:opacity-50"
                      >
                        {restoreBusyPath === row.path ? "還原中…" : "還原"}
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div>
              <label className="block text-xs text-gray-600 mb-1">
                從指定備份檔還原
              </label>
              <div className="flex flex-wrap gap-2">
                <input
                  type="text"
                  value={manualRestorePath}
                  onChange={(e) => setManualRestorePath(e.target.value)}
                  placeholder="備份檔完整路徑"
                  className="flex-1 min-w-[12rem] px-3 py-2 border border-gray-300 rounded-md text-sm"
                />
                <button
                  type="button"
                  onClick={() => void handlePickRestoreFile()}
                  className="btn"
                >
                  選擇檔案…
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void handleRestoreBackup(
                      manualRestorePath,
                      manualRestorePath
                    )
                  }
                  disabled={
                    !manualRestorePath.trim() ||
                    !!restoreBusyPath ||
                    backupBusy
                  }
                  className="btn text-red-700"
                >
                  還原此檔
                </button>
              </div>
            </div>
          </div>
        </section>

        <section data-section="AI 接口">
          <AiAccessPanel
            enabled={settings.aiAccessEnabled}
            onChange={(aiAccessEnabled) =>
              setSettings({ ...settings, aiAccessEnabled })
            }
          />
        </section>

        <div className="sticky -bottom-4 z-10 -mx-4 border-t bg-white px-4 py-3 md:-bottom-6 md:-mx-6 md:px-6">
          <button
            onClick={handleSaveSettings}
            disabled={saving || !!loadError}
            className="btn-primary"
          >
            {saving ? "儲存中..." : "儲存設定"}
          </button>
        </div>
      </div>
    </div>
  );
}
