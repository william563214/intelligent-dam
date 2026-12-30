import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  batchEditFilesMetadata,
  enqueuePipelineJobs,
  executeBatchOrganize,
  getLastUndoableOrganizeBatch,
  getSettings,
  listFilteredFileIds,
  listStudios,
  listTags,
  organizeEligibleFiles,
  previewBatchOrganize,
  queryLibrary,
  getLibraryDataVersion,
  queryLibraryPendingCounts,
  undoLastOrganizeBatch,
} from "../api";
import type {
  BatchEditFilesMetadataRequest,
  EnqueueResult,
  FileWithMetadata,
  LibraryPendingCounts,
  LibraryPendingKind,
  LibraryQueryResult,
  OrganizeBatch,
  OrganizePreviewResult,
  PipelineProgressEvent,
  ScanCoverProgressEvent,
  ScanPhashProgressEvent,
  Tag,
} from "../types";
import { notify_library_changed } from "../utils/libraryChanged";
import { settle_listen_promise } from "../utils/eventListen";
import {
  handle_resolve_suspected,
  resolve_success_message,
} from "../utils/resolveSuspectedDuplicate";
import {
  collision_success_message,
  handle_resolve_path_collision,
} from "../utils/resolvePathCollision";
import { ask } from "../utils/ask";
import {
  handle_confirm_batch_organize,
  handle_confirm_batch_undo,
  organize_batch_label,
  plans_from_preview_items,
} from "../utils/batchOrganizeConfirm";
import { library_selection_scope_key } from "../utils/batchEditConfirm";
import { format_scan_phash_progress } from "../utils/scanPhashProgress";
import {
  bare_hash_library_draft,
  library_filter_storage_key,
  navigate_app_route,
  resolve_library_draft_from_hash,
  serialize_library_draft,
} from "../utils/appRoute";
import {
  default_library_filter_draft,
  draft_to_library_query,
  draft_to_pending_counts_query,
  empty_library_pending_counts,
  library_default_page_size,
  library_empty_message,
  library_filter_chips,
  library_filters_active,
  library_metadata_options,
  library_pending_chip_class,
  library_pending_chip_label,
  library_pending_kind_options,
  library_sort_options,
  library_status_options,
  library_total_pages,
  next_library_request_id,
  should_apply_library_response,
  should_refresh_library_on_pipeline_progress,
  should_refresh_library_on_scan_cover_progress,
  toggle_tag_id,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import {
  library_view_mode_options,
  peek_library_view_mode,
  resolve_library_view_mode,
  write_library_view_mode,
  type LibraryViewMode,
} from "../utils/libraryViewMode";
import {
  clamp_default_page_size,
  library_page_size_options,
} from "../utils/uiSettingsDefaults";
import AdvancedFilters from "./AdvancedFilters";
import BatchMetadataEditDialog from "./BatchMetadataEditDialog";
import Icon from "./Icon";
import Menu from "./Menu";
import SmartListBar from "./SmartListBar";
import VideoCard from "./VideoCard";
import VideoListRow from "./VideoListRow";
import VideoWallTile from "./VideoWallTile";

const page_size_chosen_key = "idam.pageSizeChosen";
const refresh_failed_note = "，但清單更新失敗，請按重新整理";

function normalize_library_draft(
  library?: LibraryFilterDraft
): LibraryFilterDraft {
  if (!library) return default_library_filter_draft();
  return {
    ...default_library_filter_draft(),
    ...library,
    tagIds: [...(library.tagIds || [])],
    pendingKind: library.pendingKind ?? null,
  };
}

interface FileBrowserProps {
  library?: LibraryFilterDraft;
  onLibraryChange?: (draft: LibraryFilterDraft) => void;
  onOpenFile?: (fileId: number) => void;
}

/** 略過 means nothing left to do, so files past the limit are named on their own */
function enqueue_summary(result: EnqueueResult, how_to_continue: string): string {
  const rest = result.notQueued.length;
  return (
    `已排入 ${result.enqueued} 個任務（略過 ${result.skipped}）` +
    (rest > 0 ? `。還有 ${rest} 部未排入，${how_to_continue}` : "")
  );
}

export default function FileBrowser({
  library,
  onLibraryChange,
  onOpenFile,
}: FileBrowserProps = {}) {
  const [files, setFiles] = useState<FileWithMetadata[]>([]);
  const [total, setTotal] = useState(0);
  const [filter, setFilter] = useState<LibraryFilterDraft>(() =>
    normalize_library_draft(library)
  );
  const [titleInput, setTitleInput] = useState(
    () => normalize_library_draft(library).titleContains
  );
  const [availableTags, setAvailableTags] = useState<Tag[]>([]);
  const [availableStudios, setAvailableStudios] = useState<string[]>([]);
  const [scanRoots, setScanRoots] = useState<string[]>([]);
  const [pendingCounts, setPendingCounts] = useState<LibraryPendingCounts>(
    empty_library_pending_counts
  );
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchMessage, setBatchMessage] = useState<string | null>(null);
  const [settingsProblem, setSettingsProblem] = useState<string | null>(null);
  const [batchEditOpen, setBatchEditOpen] = useState(false);
  const [resolveBusyId, setResolveBusyId] = useState<number | null>(null);
  const [organizePreview, setOrganizePreview] =
    useState<OrganizePreviewResult | null>(null);
  const [undoableBatch, setUndoableBatch] = useState<OrganizeBatch | null>(
    null
  );
  const [scanPhashProgress, setScanPhashProgress] =
    useState<ScanPhashProgressEvent | null>(null);
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [viewMode, setViewMode] = useState<LibraryViewMode>(() =>
    resolve_library_view_mode()
  );
  const applied_settings_defaults_ref = useRef(false);
  const loadFiles_ref = useRef<
    (draft: LibraryFilterDraft, quiet?: boolean) => Promise<unknown>
  >(async () => {});
  const refresh_timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clear_progress_timer = useRef<ReturnType<typeof setTimeout> | null>(
    null
  );
  const search_timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const filter_ref = useRef(filter);
  filter_ref.current = filter;
  const request_id_ref = useRef(0);
  /** The list the user asked for has not arrived: the cards are not its cards */
  const awaited_ref = useRef(false);
  const selection_scope_ref = useRef(library_selection_scope_key(filter));
  // Ignore library prop echoes that originated from this browser
  const last_external_library_ref = useRef(
    serialize_library_draft(normalize_library_draft(library))
  );

  // An answer that arrives after leaving must not write its filter over the new one
  const mounted_ref = useRef(true);
  useEffect(() => {
    mounted_ref.current = true;
    return () => {
      mounted_ref.current = false;
    };
  }, []);

  const applyLibraryResult = useCallback(
    (result: LibraryQueryResult) => {
      if (!mounted_ref.current) return;
      awaited_ref.current = false;
      setFiles(result.items);
      setTotal(result.total);
      const next: LibraryFilterDraft = {
        ...filter_ref.current,
        page: result.page,
        pageSize: result.pageSize,
      };
      setFilter(next);
      last_external_library_ref.current = serialize_library_draft(next);
      onLibraryChange?.(next);
      // Clear selection only when filter scope changes keep cross-page picks
      const scope = library_selection_scope_key(next);
      if (scope !== selection_scope_ref.current) {
        selection_scope_ref.current = scope;
        setSelected(new Set());
      }
      // Clear loading here so a scan refresh that superseded loadFiles
      // does not leave the UI stuck on 載入中
      setLoading(false);
    },
    [onLibraryChange]
  );

  const loadFilterOptions = useCallback(async () => {
    try {
      // Unreadable settings must not take the tags and studios of the library along
      const settings_answer = getSettings().then(
        (value) => ({ value, reason: null }),
        (err) => ({ value: null, reason: String(err) })
      );
      const [tags, studios] = await Promise.all([listTags(), listStudios()]);
      if (!mounted_ref.current) return;
      setAvailableTags(tags);
      setAvailableStudios(studios);
      const { value: settings, reason } = await settings_answer;
      if (!mounted_ref.current) return;
      setSettingsProblem(reason);
      if (!settings) return;
      setScanRoots(settings.scanDirectories || []);

      // #98: apply settings defaults when the user has no personal override
      if (!applied_settings_defaults_ref.current) {
        applied_settings_defaults_ref.current = true;
        if (peek_library_view_mode() === null) {
          setViewMode(
            resolve_library_view_mode(settings.defaultLibraryView ?? "grid")
          );
        }
        const hash = window.location.hash || "";
        const query = hash.includes("?")
          ? hash.slice(hash.indexOf("?") + 1)
          : "";
        const url_has_page_size = new URLSearchParams(query).has("pageSize");
        // The address leaves out 40, so a chosen 40 is noted on its own
        let session_has_page_size = false;
        try {
          const raw = sessionStorage.getItem(library_filter_storage_key);
          session_has_page_size =
            sessionStorage.getItem(page_size_chosen_key) != null ||
            (!!raw && new URLSearchParams(raw).has("pageSize"));
        } catch {
          session_has_page_size = false;
        }
        if (!url_has_page_size && !session_has_page_size) {
          const wanted = clamp_default_page_size(
            settings.defaultPageSize,
            library_default_page_size
          );
          const current = filter_ref.current;
          if (wanted !== current.pageSize) {
            const next = { ...current, pageSize: wanted, page: 1 };
            setFilter(next);
            last_external_library_ref.current = serialize_library_draft(next);
            onLibraryChange?.(next);
            // loadFiles is declared below; schedule after paint via ref tick
            queueMicrotask(() => {
              void loadFiles_ref.current(next);
            });
          }
        }
      }
    } catch (err) {
      console.error("Failed to load library filter options:", err);
    }
  }, [onLibraryChange]);

  const loadPendingCounts = useCallback(
    async (draft: LibraryFilterDraft, request_id: number) => {
      try {
        const counts = await queryLibraryPendingCounts(
          draft_to_pending_counts_query(draft)
        );
        if (
          !should_apply_library_response(request_id, request_id_ref.current)
        ) {
          return;
        }
        setPendingCounts(counts);
      } catch (err) {
        console.error("Failed to load library pending counts:", err);
      }
    },
    []
  );

  const loadFiles = useCallback(
    /**
     * quiet keeps the current cards on screen, and with them the scroll position.
     * False when the list could not be loaded.
     */
    async (draft: LibraryFilterDraft, quiet = false): Promise<boolean> => {
      const request_id = next_library_request_id(request_id_ref.current);
      request_id_ref.current = request_id;
      try {
        if (!quiet) {
          awaited_ref.current = true;
          setLoading(true);
          setError(null);
        }
        const [result] = await Promise.all([
          queryLibrary(draft_to_library_query(draft)),
          loadPendingCounts(draft, request_id),
        ]);
        if (
          !should_apply_library_response(request_id, request_id_ref.current)
        ) {
          return true;
        }
        setError(null);
        applyLibraryResult(result);
        return true;
      } catch (err) {
        if (
          !should_apply_library_response(request_id, request_id_ref.current)
        ) {
          return true;
        }
        if (quiet && !awaited_ref.current) {
          console.error("Failed to refresh files:", err);
          return false;
        }
        setError(err instanceof Error ? err.message : String(err));
        return false;
      } finally {
        if (should_apply_library_response(request_id, request_id_ref.current)) {
          setLoading(false);
        }
      }
    },
    [applyLibraryResult, loadPendingCounts]
  );
  loadFiles_ref.current = loadFiles;

  // Pick up changes an AI assistant made through the interface
  useEffect(() => {
    let last: number | null = null;
    const check = () => {
      if (document.hidden) return;
      getLibraryDataVersion()
        .then((version) => {
          const changed = last !== null && version !== last;
          last = version;
          if (!changed) return;
          void loadFiles_ref.current(filter_ref.current, true);
          notify_library_changed();
        })
        .catch((err) => console.error("Failed to check for changes:", err));
    };
    check();
    const timer = window.setInterval(check, 5000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    void loadFiles(filter_ref.current);
    void loadFilterOptions();
    void refreshUndoable();
  }, [loadFiles, loadFilterOptions]);

  // Sync when hash / parent library draft changes (category page → library)
  useEffect(() => {
    if (!library) return;
    const incoming = normalize_library_draft(library);
    const serialized = serialize_library_draft(incoming);
    if (serialized === last_external_library_ref.current) {
      return;
    }
    last_external_library_ref.current = serialized;
    // Cancel pending title debounce so hash sync is not overwritten (#136 N6 / #141 N-d)
    if (search_timer.current) {
      clearTimeout(search_timer.current);
      search_timer.current = null;
    }
    setFilter(incoming);
    setTitleInput(incoming.titleContains);
    void loadFiles(incoming);
  }, [library, loadFiles]);

  // Browser back/forward: follow hash even when parent library prop is sticky (#141 N-d)
  useEffect(() => {
    const apply_hash_filters = () => {
      const hash = window.location.hash || "";
      const query = hash.includes("?") ? hash.slice(hash.indexOf("?") + 1) : "";
      const params = new URLSearchParams(query);
      const incoming = normalize_library_draft(
        resolve_library_draft_from_hash(params, bare_hash_library_draft())
      );
      const serialized = serialize_library_draft(incoming);
      if (serialized === last_external_library_ref.current) {
        return;
      }
      last_external_library_ref.current = serialized;
      if (search_timer.current) {
        clearTimeout(search_timer.current);
        search_timer.current = null;
      }
      setFilter(incoming);
      setTitleInput(incoming.titleContains);
      // Do not call onLibraryChange here — parent hashchange already owns the route
      // Avoid rewrite loops when App.replaceState dispatches hashchange
      void loadFiles(incoming);
    };
    window.addEventListener("hashchange", apply_hash_filters);
    return () => window.removeEventListener("hashchange", apply_hash_filters);
  }, [loadFiles]);

  const scheduleLibraryRefresh = useCallback(() => {
    if (refresh_timer.current) {
      clearTimeout(refresh_timer.current);
    }
    refresh_timer.current = setTimeout(() => {
      // Refresh tags/studios after scan scrape or library updates (#136 N8)
      void loadFilterOptions();
      notify_library_changed();
      void loadFiles(filter_ref.current, true);
    }, 250);
  }, [loadFiles, loadFilterOptions]);

  useEffect(() => {
    let cancelled = false;
    let unlisten_scan: (() => void) | undefined;
    let unlisten_pipeline: (() => void) | undefined;
    let unlisten_cover: (() => void) | undefined;

    listen<ScanPhashProgressEvent>("scan-phash-progress", (event) => {
      const payload = event.payload;
      setScanPhashProgress(payload);
      scheduleLibraryRefresh();
      if (payload.phase === "finished" || payload.phase === "failed") {
        if (clear_progress_timer.current) {
          clearTimeout(clear_progress_timer.current);
        }
        clear_progress_timer.current = setTimeout(() => {
          setScanPhashProgress(null);
          clear_progress_timer.current = null;
        }, 1500);
      }
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlisten_scan = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen scan-phash-progress:", err);
      });

    listen<PipelineProgressEvent>("watcher-pipeline-progress", (event) => {
      const payload = event.payload;
      if (
        !should_refresh_library_on_pipeline_progress(
          payload.step,
          payload.status
        )
      ) {
        return;
      }
      scheduleLibraryRefresh();
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlisten_pipeline = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen watcher-pipeline-progress:", err);
      });

    listen<ScanCoverProgressEvent>("scan-cover-progress", (event) => {
      if (!should_refresh_library_on_scan_cover_progress(event.payload.phase)) {
        return;
      }
      scheduleLibraryRefresh();
    })
      .then((fn) => {
        settle_listen_promise(cancelled, fn, (u) => {
          unlisten_cover = u;
        });
      })
      .catch((err) => {
        console.error("Failed to listen scan-cover-progress:", err);
      });

    return () => {
      cancelled = true;
      if (unlisten_scan) {
        unlisten_scan();
      }
      if (unlisten_pipeline) {
        unlisten_pipeline();
      }
      if (unlisten_cover) {
        unlisten_cover();
      }
      if (refresh_timer.current) {
        clearTimeout(refresh_timer.current);
      }
      if (clear_progress_timer.current) {
        clearTimeout(clear_progress_timer.current);
      }
      if (search_timer.current) {
        clearTimeout(search_timer.current);
      }
    };
  }, [scheduleLibraryRefresh]);

  const applyFilterPatch = (patch: Partial<LibraryFilterDraft>) => {
    const next: LibraryFilterDraft = {
      ...filter_ref.current,
      ...patch,
      page: patch.page ?? 1,
    };
    if (patch.page !== undefined) {
      next.page = patch.page;
    }
    setFilter(next);
    last_external_library_ref.current = serialize_library_draft(next);
    onLibraryChange?.(next);
    void loadFiles(next);
  };

  const onTitleInputChange = (value: string) => {
    setTitleInput(value);
    if (search_timer.current) {
      clearTimeout(search_timer.current);
    }
    search_timer.current = setTimeout(() => {
      applyFilterPatch({ titleContains: value, page: 1 });
    }, 250);
  };

  const replaceFilter = (next: LibraryFilterDraft) => {
    // Cancel pending title debounce so a stale search cannot overwrite this (#136 N6)
    if (search_timer.current) {
      clearTimeout(search_timer.current);
      search_timer.current = null;
    }
    setTitleInput(next.titleContains);
    setFilter(next);
    last_external_library_ref.current = serialize_library_draft(next);
    onLibraryChange?.(next);
    void loadFiles(next);
  };

  const clearFilters = () =>
    replaceFilter(default_library_filter_draft(filter.pageSize));

  const toggleSelect = (fileId: number) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(fileId)) {
        next.delete(fileId);
      } else {
        next.add(fileId);
      }
      return next;
    });
  };

  const selectAll = () => {
    setSelected(new Set(files.map((f) => f.file.id)));
  };

  const selectAllFiltered = async () => {
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const asked = filter_ref.current;
      const scope = library_selection_scope_key(asked);
      const ids = await listFilteredFileIds(draft_to_library_query(asked));
      if (library_selection_scope_key(filter_ref.current) !== scope) {
        setBatchMessage("篩選已變更，未全選。請再按一次");
        return;
      }
      selection_scope_ref.current = scope;
      setSelected(new Set(ids));
      setBatchMessage(`已全選目前篩選 ${ids.length} 部`);
    } catch (err) {
      setBatchMessage(
        `全選目前篩選失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setBatchBusy(false);
    }
  };

  const clearSelection = () => {
    setSelected(new Set());
  };

  const runBatchEdit = async (request: BatchEditFilesMetadataRequest) => {
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await batchEditFilesMetadata(request);
      setBatchMessage(
        `批次編輯完成：影響 ${result.affectedFiles} 部（標籤 ${result.tagsChanged}／演員 ${result.actorsChanged}／廠商 ${result.studioChanged}）`
      );
      setBatchEditOpen(false);
      clearSelection();
      await Promise.all([loadFiles(filter_ref.current), loadFilterOptions()]);
      notify_library_changed();
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      const message = /file_id=\d+ not found/.test(reason)
        ? "選取中有影片已不在片庫，這次沒有修改任何影片。請清除選取後重新選取。"
        : reason;
      setBatchMessage(`批次編輯失敗: ${message}`);
      throw new Error(message);
    } finally {
      setBatchBusy(false);
    }
  };

  const runBatch = async (
    label: string,
    options: {
      enableScrape?: boolean;
      enableMove?: boolean;
      enablePreview?: boolean;
    }
  ) => {
    if (selected.size === 0) {
      alert("請先勾選至少一個檔案");
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await enqueuePipelineJobs([...selected], options);
      setBatchMessage(
        `${label}：${enqueue_summary(result, "勾選已保留，請再執行一次")}`
      );
      setSelected(new Set(result.notQueued));
    } catch (err) {
      setBatchMessage(
        `${label}失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setBatchBusy(false);
    }
  };

  const handleResolveSuspected = async (
    fileId: number,
    action: "confirm" | "ignore"
  ) => {
    setResolveBusyId(fileId);
    setBatchMessage(null);
    const result = await handle_resolve_suspected(fileId, action);
    if (!result.ok) {
      if (result.error !== "已取消確認") {
        setBatchMessage(`疑似重複處理失敗: ${result.error}`);
      }
      setResolveBusyId(null);
      return;
    }
    if (action === "confirm") {
      // Its record is gone; keeping the id would fail the whole next batch
      setSelected((prev) => new Set([...prev].filter((id) => id !== fileId)));
    }
    const refreshed = await loadFiles(filter_ref.current, true);
    notify_library_changed();
    const enqueued =
      result.outcome.kind === "ignored"
        ? result.outcome.pipelineEnqueued
        : false;
    setBatchMessage(
      resolve_success_message(action, fileId, enqueued) +
        (refreshed ? "" : refresh_failed_note)
    );
    setResolveBusyId(null);
  };

  const handleResolvePathCollision = async (
    fileId: number,
    action: "suffix" | "skip" | "overwrite",
    desiredPath: string
  ) => {
    setResolveBusyId(fileId);
    setBatchMessage(null);
    const result = await handle_resolve_path_collision(
      fileId,
      action,
      desiredPath
    );
    if (!result.ok) {
      if (result.error !== "已取消覆蓋") {
        setBatchMessage(`路徑碰撞處理失敗: ${result.error}`);
      }
      setResolveBusyId(null);
      return;
    }
    const refreshed = await loadFiles(filter_ref.current, true);
    notify_library_changed();
    const newPath =
      result.outcome.kind === "suffix" || result.outcome.kind === "overwrite"
        ? result.outcome.newPath
        : undefined;
    const keptOldFile =
      result.outcome.kind === "overwrite" ? result.outcome.keptOldFile : null;
    setBatchMessage(
      collision_success_message(action, fileId, newPath, keptOldFile) +
        (refreshed ? "" : refresh_failed_note)
    );
    setResolveBusyId(null);
  };

  const refreshUndoable = async () => {
    try {
      setUndoableBatch(await getLastUndoableOrganizeBatch());
    } catch {
      setUndoableBatch(null);
    }
  };

  const handleOneClickOrganize = async () => {
    if (
      !(await ask(
        "對媒體庫中所有可整理檔案執行刮削 → 模板搬運 → 預覽？已完成步驟會自動略過。\n這些搬移無法一鍵還原。"
      ))
    ) {
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await organizeEligibleFiles();
      setBatchMessage(
        `一鍵整理：${enqueue_summary(result, "請再執行一次")}` +
          (result.notice ? `。${result.notice}` : "")
      );
    } catch (err) {
      setBatchMessage(
        `一鍵整理失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setBatchBusy(false);
    }
  };

  const handlePreviewOrganize = async () => {
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const ids = selected.size > 0 ? [...selected] : undefined;
      const preview = await previewBatchOrganize(ids);
      setOrganizePreview(preview);
      setBatchMessage(
        `整理預覽：可搬移 ${preview.moveCount}，略過 ${preview.skipCount}（尚未寫入檔案系統）`
      );
    } catch (err) {
      setBatchMessage(
        `整理預覽失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setBatchBusy(false);
    }
  };

  const handleConfirmOrganize = async () => {
    if (!organizePreview) {
      return;
    }
    const plans = plans_from_preview_items(organizePreview.items);
    if (plans.length === 0) {
      setBatchMessage("沒有可執行的搬移項目");
      return;
    }
    if (!(await handle_confirm_batch_organize(plans.length))) {
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await executeBatchOrganize(plans);
      setOrganizePreview(null);
      setBatchMessage(
        `批次整理完成：成功 ${result.moved}，略過 ${result.skipped}，計畫變更 ${result.planChanged}，失敗 ${result.failed}${
          result.unfinished
            ? `，${result.unfinished} 項結果不明，下次啟動會再確認`
            : ""
        }（batch #${result.batchId}）`
      );
      await loadFiles(filter_ref.current);
      notify_library_changed();
      await refreshUndoable();
    } catch (err) {
      setBatchMessage(
        `批次整理失敗: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setBatchBusy(false);
    }
  };

  const handleUndoLastBatch = async () => {
    if (!(await handle_confirm_batch_undo(undoableBatch))) {
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await undoLastOrganizeBatch(undoableBatch?.id);
      const hint = result.hint ? ` — ${result.hint}` : "";
      setBatchMessage(
        `還原完成：成功 ${result.undone}，拒絕 ${result.refused}（batch #${result.batchId}，狀態 ${result.batch.status}）${hint}`
      );
      await loadFiles(filter_ref.current);
      notify_library_changed();
      await refreshUndoable();
    } catch (err) {
      setBatchMessage(
        `還原失敗: ${err instanceof Error ? err.message : String(err)}`
      );
      await refreshUndoable();
    } finally {
      setBatchBusy(false);
    }
  };

  const setPendingKind = (kind: LibraryPendingKind | null) => {
    applyFilterPatch({ pendingKind: kind, page: 1 });
  };

  const setLibraryViewMode = (mode: LibraryViewMode) => {
    setViewMode(mode);
    write_library_view_mode(mode);
  };

  const filtersActive = library_filters_active(filter);
  const emptyMessage = library_empty_message(
    total,
    filtersActive,
    filter.pendingKind
  );
  const totalPages = library_total_pages(total, filter.pageSize);

  const filterChips = library_filter_chips(filter, availableTags);

  return (
    <div>
      <h2 className="sr-only">片庫</h2>
      <div className="mb-3 space-y-3">
        <div className="flex flex-wrap items-center gap-2">
          <label className="relative min-w-[12rem] flex-1">
            <span className="sr-only">搜尋標題或檔名</span>
            <span className="pointer-events-none absolute inset-y-0 left-2.5 flex items-center text-gray-500">
              <Icon name="search" />
            </span>
            <input
              type="search"
              value={titleInput}
              onChange={(e) => onTitleInputChange(e.target.value)}
              placeholder="搜尋標題或檔名"
              className="w-full rounded-md border border-gray-300 py-1.5 pl-8 pr-3 text-sm"
            />
          </label>
          <button
            type="button"
            aria-expanded={filtersOpen}
            aria-controls="library-filter-panel"
            onClick={() => setFiltersOpen((prev) => !prev)}
            className="btn"
          >
            <Icon name="filter" />
            篩選{filterChips.length > 0 ? ` ${filterChips.length}` : ""}
          </button>
          <div className="flex">
            <select
              aria-label="排序"
              value={filter.sortBy}
              onChange={(e) =>
                applyFilterPatch({
                  sortBy: e.target.value as LibraryFilterDraft["sortBy"],
                  page: 1,
                })
              }
              className="rounded-l-md border border-gray-300 px-2 py-1.5 text-sm"
            >
              {library_sort_options.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
            <button
              type="button"
              onClick={() =>
                applyFilterPatch({
                  sortDir: filter.sortDir === "desc" ? "asc" : "desc",
                  page: 1,
                })
              }
              className="btn -ml-px rounded-l-none px-2"
              aria-label={
                filter.sortDir === "desc" ? "降序，改為升序" : "升序，改為降序"
              }
              title={filter.sortDir === "desc" ? "降序" : "升序"}
            >
              <Icon name={filter.sortDir === "desc" ? "down" : "up"} />
            </button>
          </div>
          <div
            className="flex rounded-md border border-gray-300 bg-white p-0.5"
            role="group"
            aria-label="片庫檢視模式"
            data-testid="library-view-mode-switcher"
          >
            {library_view_mode_options.map((opt) => (
              <button
                key={opt.value}
                type="button"
                onClick={() => setLibraryViewMode(opt.value)}
                aria-pressed={viewMode === opt.value}
                aria-label={opt.aria_label}
                title={opt.label}
                data-testid={`library-view-mode-${opt.value}`}
                className={`rounded p-1.5 ${
                  viewMode === opt.value
                    ? "bg-blue-100 text-blue-800"
                    : "text-gray-600 hover:bg-gray-100"
                }`}
              >
                <Icon name={opt.value} />
              </button>
            ))}
          </div>
          <button
            type="button"
            onClick={() =>
              navigate_app_route({ kind: "tab", tab: "wall", library: filter })
            }
            className="btn"
            title="用全螢幕封面牆瀏覽並播放目前篩選的影片"
          >
            <Icon name="play" />
            播放牆
          </button>
          <Menu
            label="整理"
            items={[
              {
                label: "預覽整理",
                hint:
                  selected.size > 0
                    ? `已選的 ${selected.size} 部，確認後才會搬移`
                    : "整個片庫，確認後才會搬移",
                disabled: batchBusy,
                onSelect: () => void handlePreviewOrganize(),
              },
              {
                label: "一鍵整理",
                hint: "對可整理的影片刮削、搬移並產生預覽",
                disabled: batchBusy,
                onSelect: () => void handleOneClickOrganize(),
              },
              {
                label: "還原上一批",
                hint: undoableBatch
                  ? organize_batch_label(undoableBatch)
                  : "尚無可還原批次",
                disabled: batchBusy || !undoableBatch,
                onSelect: () => void handleUndoLastBatch(),
              },
            ]}
          />
          <button
            type="button"
            onClick={() => {
              void loadFiles(filter_ref.current);
              void loadFilterOptions();
              void refreshUndoable();
              notify_library_changed();
            }}
            className="btn px-2"
            aria-label="重新整理"
            title="重新整理"
          >
            <Icon name="refresh" />
          </button>
        </div>

        {/* Stays mounted so half-typed numbers survive closing the panel */}
        <div id="library-filter-panel" hidden={!filtersOpen}>
          <div className="space-y-3 rounded-lg border bg-white p-3">
            <div className="flex flex-wrap items-center gap-2">
              <select
                aria-label="狀態"
                value={filter.status}
                onChange={(e) =>
                  applyFilterPatch({ status: e.target.value, page: 1 })
                }
                className="rounded border border-gray-300 px-2 py-1.5 text-sm"
              >
                {library_status_options.map((opt) => (
                  <option key={opt.value || "all"} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
              <select
                aria-label="廠商"
                value={filter.studio}
                onChange={(e) =>
                  applyFilterPatch({ studio: e.target.value, page: 1 })
                }
                className="rounded border border-gray-300 px-2 py-1.5 text-sm"
              >
                <option value="">全部廠商</option>
                {availableStudios.map((studio) => (
                  <option key={studio} value={studio}>
                    {studio}
                  </option>
                ))}
              </select>
              <select
                aria-label="路徑"
                value={filter.pathPrefix}
                onChange={(e) =>
                  applyFilterPatch({ pathPrefix: e.target.value, page: 1 })
                }
                className="rounded border border-gray-300 px-2 py-1.5 text-sm"
              >
                <option value="">全部路徑</option>
                {scanRoots.map((root) => (
                  <option key={root} value={root}>
                    {root}
                  </option>
                ))}
                {filter.pathPrefix && !scanRoots.includes(filter.pathPrefix) ? (
                  <option value={filter.pathPrefix}>{filter.pathPrefix}</option>
                ) : null}
              </select>
              <select
                aria-label="Metadata"
                value={filter.hasMetadata}
                onChange={(e) =>
                  applyFilterPatch({
                    hasMetadata: e.target.value as "" | "yes" | "no",
                    page: 1,
                  })
                }
                className="rounded border border-gray-300 px-2 py-1.5 text-sm"
              >
                {library_metadata_options.map((opt) => (
                  <option key={opt.value || "any"} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
            <AdvancedFilters
              open={filtersOpen}
              filter={filter}
              onChange={(patch) => applyFilterPatch({ ...patch, page: 1 })}
            />
            {availableTags.length > 0 && (
              <div className="flex max-h-40 flex-wrap gap-1 overflow-y-auto">
                {availableTags.map((tag) => {
                  const active = filter.tagIds.includes(tag.id);
                  return (
                    <button
                      key={tag.id}
                      type="button"
                      onClick={() =>
                        applyFilterPatch({
                          tagIds: toggle_tag_id(filter.tagIds, tag.id),
                          page: 1,
                        })
                      }
                      className={`px-2 py-1 text-xs rounded border ${
                        active
                          ? "bg-blue-600 text-white border-blue-600"
                          : "bg-white text-gray-700 border-gray-300 hover:bg-gray-50"
                      }`}
                      title={tag.category || undefined}
                    >
                      {tag.name}
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </div>

        {filter.pendingKind !== null && (
          <div className="flex flex-wrap items-center gap-2">
            {library_pending_kind_options.map((opt) => {
              const count = pendingCounts[opt.count_key];
              const active = filter.pendingKind === opt.value;
              return (
                <button
                  key={opt.value}
                  type="button"
                  onClick={() => setPendingKind(active ? null : opt.value)}
                  className={`px-2.5 py-1 text-xs rounded border ${library_pending_chip_class(
                    active,
                    count
                  )}`}
                  title={
                    count === 0
                      ? `${opt.label}目前沒有待辦`
                      : `篩選${opt.label}`
                  }
                >
                  {library_pending_chip_label(opt.label, count)}
                </button>
              );
            })}
          </div>
        )}

        <div className="flex flex-wrap items-center gap-2 text-sm">
          <span className="text-gray-700">共 {total.toLocaleString()} 部</span>
          {filter.pathPrefix.trim() ? (
            <span
              data-testid="library-folder-filter-chip"
              className="inline-flex max-w-full items-center gap-2 rounded border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs text-blue-800"
              title={filter.pathPrefix}
            >
              <span className="truncate">{filter.pathPrefix}</span>
              <button
                type="button"
                data-testid="library-folder-filter-clear"
                onClick={() => applyFilterPatch({ pathPrefix: "", page: 1 })}
                className="shrink-0 rounded px-1 text-blue-700 hover:bg-blue-100"
              >
                清除
              </button>
            </span>
          ) : null}
          {filterChips.map((chip) => (
            <button
              key={chip.key}
              type="button"
              title={`移除「${chip.label}」`}
              onClick={() => applyFilterPatch({ ...chip.clear, page: 1 })}
              className="inline-flex items-center gap-1 rounded-md border border-gray-300 bg-white px-2 py-0.5 text-xs text-gray-800 hover:bg-gray-100"
            >
              {chip.label}
              <Icon name="close" className="h-3 w-3" />
            </button>
          ))}
          {filtersActive && (
            <button type="button" onClick={clearFilters} className="btn-link">
              清除條件
            </button>
          )}
          <SmartListBar filter={filter} />
          <span className="ml-auto flex items-center gap-2">
            <button
              type="button"
              onClick={selectAll}
              disabled={files.length === 0}
              className="btn-link"
              data-testid="library-select-page"
              title="只選取目前頁面的項目"
              aria-label="全選本頁"
            >
              全選本頁
            </button>
            <button
              type="button"
              onClick={() => void selectAllFiltered()}
              disabled={batchBusy || total === 0}
              className="btn-link"
              data-testid="library-select-filtered"
            >
              全選目前篩選
            </button>
          </span>
        </div>
      </div>

      {organizePreview && (
        <div className="mb-4 max-h-56 overflow-y-auto rounded-lg bg-white p-3 shadow text-sm">
          <div className="mb-2 font-medium text-gray-800">
            整理預覽（唯讀）— 可搬 {organizePreview.moveCount}／略過{" "}
            {organizePreview.skipCount}
            <span className="ml-3 inline-flex gap-2">
              <button
                type="button"
                onClick={() => void handleConfirmOrganize()}
                disabled={batchBusy || organizePreview.moveCount === 0}
                className="btn-primary"
              >
                確認執行
              </button>
              <button
                type="button"
                onClick={() => setOrganizePreview(null)}
                className="btn"
              >
                關閉
              </button>
            </span>
          </div>
          <ul className="space-y-1 font-mono text-xs text-gray-700">
            {organizePreview.items.map((item) => (
              <li key={item.fileId}>
                <span className="text-gray-500">[{item.outcome}]</span>{" "}
                {item.srcPath || "(無來源)"} → {item.dstPath || "(無目的)"}
                {item.detail ? ` — ${item.detail}` : ""}
              </li>
            ))}
          </ul>
        </div>
      )}

      {batchMessage && (
        <p className="mb-4 text-sm text-gray-700">{batchMessage}</p>
      )}

      {settingsProblem && (
        <p className="mb-4 text-sm text-red-700">
          設定檔讀不到，預設檢視與掃描目錄暫時沒有套用，請到「設定」處理。{settingsProblem}
        </p>
      )}

      {scanPhashProgress && scanPhashProgress.total > 0 && (
        <p className="mb-4 text-sm text-amber-800">
          掃描 phash：
          {format_scan_phash_progress(scanPhashProgress) ??
            `${scanPhashProgress.completed}/${scanPhashProgress.total}`}
        </p>
      )}

      {loading && (
        <div className="flex items-center justify-center h-64">
          <div className="text-gray-500">載入中...</div>
        </div>
      )}

      {!loading && error && (
        <div className="flex items-center justify-center h-64">
          <div className="text-red-500">錯誤: {error}</div>
        </div>
      )}

      {!loading && !error && emptyMessage && (
        <div className="flex items-center justify-center h-64">
          <div className="text-gray-500">{emptyMessage}</div>
        </div>
      )}

      {!loading && !error && files.length > 0 && viewMode === "grid" && (
        <div
          className="grid grid-cols-[repeat(auto-fill,minmax(210px,1fr))] gap-x-4 gap-y-5"
          data-testid="library-view-grid"
        >
          {files.map((item) => {
            const checked = selected.has(item.file.id);
            return (
              <div key={item.file.id} className="group relative">
                <label
                  title="選取"
                  className={`absolute left-1.5 top-1.5 z-10 flex cursor-pointer rounded-md bg-black/60 p-2 focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100 ${
                    selected.size > 0 ? "" : "opacity-0"
                  }`}
                >
                  <input
                    type="checkbox"
                    aria-label={`選取 ${
                      item.metadata?.title ||
                      item.file.path.split(/[/\\]/).pop()
                    }`}
                    checked={checked}
                    onChange={() => toggleSelect(item.file.id)}
                    className="h-4 w-4 accent-blue-600"
                  />
                </label>
                <VideoCard
                  fileWithMetadata={item}
                  selected={checked}
                  onOpen={
                    onOpenFile ? () => onOpenFile(item.file.id) : undefined
                  }
                  onResolveSuspected={handleResolveSuspected}
                  onResolvePathCollision={handleResolvePathCollision}
                  resolveBusy={resolveBusyId === item.file.id}
                  scanPhashProgress={scanPhashProgress}
                />
              </div>
            );
          })}
        </div>
      )}

      {!loading && !error && files.length > 0 && viewMode === "list" && (
        <div className="space-y-2" data-testid="library-view-list">
          {files.map((item) => (
            <VideoListRow
              key={item.file.id}
              fileWithMetadata={item}
              selected={selected.has(item.file.id)}
              onToggleSelect={() => toggleSelect(item.file.id)}
              onOpen={onOpenFile ? () => onOpenFile(item.file.id) : undefined}
              onResolveSuspected={handleResolveSuspected}
              onResolvePathCollision={handleResolvePathCollision}
              resolveBusy={resolveBusyId === item.file.id}
              scanPhashProgress={scanPhashProgress}
            />
          ))}
        </div>
      )}

      {!loading && !error && files.length > 0 && viewMode === "wall" && (
        <div
          className="grid grid-cols-[repeat(auto-fill,minmax(130px,1fr))] gap-1.5"
          data-testid="library-view-wall"
        >
          {files.map((item) => (
            <VideoWallTile
              key={item.file.id}
              fileWithMetadata={item}
              selected={selected.has(item.file.id)}
              onToggleSelect={() => toggleSelect(item.file.id)}
              onOpen={onOpenFile ? () => onOpenFile(item.file.id) : undefined}
              onResolveSuspected={handleResolveSuspected}
              onResolvePathCollision={handleResolvePathCollision}
              resolveBusy={resolveBusyId === item.file.id}
              scanPhashProgress={scanPhashProgress}
            />
          ))}
        </div>
      )}

      {!loading && !error && total > 0 && (
        <div className="mt-6 flex flex-wrap items-center justify-center gap-3 text-sm text-gray-700">
          <span>
            第 {filter.page} / {totalPages} 頁
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={filter.page <= 1 || loading}
              onClick={() =>
                applyFilterPatch({ page: Math.max(1, filter.page - 1) })
              }
              className="btn"
            >
              上一頁
            </button>
            <button
              type="button"
              disabled={filter.page >= totalPages || loading}
              onClick={() => applyFilterPatch({ page: filter.page + 1 })}
              className="btn"
            >
              下一頁
            </button>
            <select
              aria-label="每頁數量"
              value={filter.pageSize}
              onChange={(e) => {
                try {
                  sessionStorage.setItem(page_size_chosen_key, "1");
                } catch {
                  // Private mode: the setting applies again next time
                }
                applyFilterPatch({
                  pageSize: Number(e.target.value) || 40,
                  page: 1,
                });
              }}
              className="rounded border border-gray-300 px-2 py-1 text-sm"
            >
              {library_page_size_options.map((size) => (
                <option key={size} value={size}>
                  每頁 {size}
                </option>
              ))}
              {!library_page_size_options.includes(filter.pageSize) && (
                <option value={filter.pageSize}>每頁 {filter.pageSize}</option>
              )}
            </select>
          </div>
        </div>
      )}

      {selected.size > 0 && (
        <div
          role="region"
          aria-label="批次操作"
          className="sticky -bottom-2 z-20 mt-4 md:-bottom-4 flex flex-wrap items-center gap-2 rounded-lg border border-gray-300 bg-white p-3 shadow-lg"
        >
          <span
            className="mr-auto text-sm font-medium text-gray-900"
            data-testid="library-selection-count"
          >
            已選 {selected.size}／篩選 {total}
          </span>
          {batchBusy && <span className="text-sm text-gray-600">處理中…</span>}
          <button
            type="button"
            disabled={batchBusy}
            onClick={() => setBatchEditOpen(true)}
            className="btn"
            data-testid="library-batch-edit"
          >
            編輯資料
          </button>
          <button
            type="button"
            disabled={batchBusy}
            onClick={() =>
              void runBatch("批量刮削", {
                enableScrape: true,
                enableMove: false,
                enablePreview: false,
              })
            }
            className="btn"
          >
            刮削
          </button>
          <button
            type="button"
            disabled={batchBusy}
            onClick={() =>
              void runBatch("批量預覽", {
                enableScrape: false,
                enableMove: false,
                enablePreview: true,
              })
            }
            className="btn"
          >
            產生預覽
          </button>
          <button
            type="button"
            disabled={batchBusy}
            onClick={async () => {
              if (
                !(await ask(
                  `對已選的 ${selected.size} 部影片刮削、搬移並產生預覽？\n這些搬移無法一鍵還原。`
                ))
              ) {
                return;
              }
              void runBatch("批量整理", {
                enableScrape: true,
                enableMove: true,
                enablePreview: true,
              });
            }}
            className="btn"
          >
            整理搬移
          </button>
          <button
            type="button"
            onClick={clearSelection}
            className="btn px-2"
            aria-label="清除選取"
            title="清除選取"
            data-testid="library-clear-selection"
          >
            <Icon name="close" />
          </button>
        </div>
      )}

      {batchEditOpen && (
        <BatchMetadataEditDialog
          fileIds={[...selected]}
          availableTags={availableTags}
          availableStudios={availableStudios}
          busy={batchBusy}
          onClose={() => {
            if (!batchBusy) setBatchEditOpen(false);
          }}
          onSubmit={runBatchEdit}
        />
      )}
    </div>
  );
}
