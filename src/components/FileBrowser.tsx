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
import { settle_listen_promise } from "../utils/eventListen";
import {
  handle_resolve_suspected,
  resolve_success_message,
} from "../utils/resolveSuspectedDuplicate";
import {
  collision_success_message,
  handle_resolve_path_collision,
} from "../utils/resolvePathCollision";
import {
  handle_confirm_batch_organize,
  handle_confirm_batch_undo,
  plans_from_preview_items,
} from "../utils/batchOrganizeConfirm";
import { library_selection_scope_key } from "../utils/batchEditConfirm";
import { format_scan_phash_progress } from "../utils/scanPhashProgress";
import {
  library_filter_storage_key,
  load_remembered_library_draft,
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
import SmartListBar from "./SmartListBar";
import VideoCard from "./VideoCard";
import VideoListRow from "./VideoListRow";
import VideoWallTile from "./VideoWallTile";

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
  const [batchEditOpen, setBatchEditOpen] = useState(false);
  const [resolveBusyId, setResolveBusyId] = useState<number | null>(null);
  const [organizePreview, setOrganizePreview] =
    useState<OrganizePreviewResult | null>(null);
  const [undoableBatch, setUndoableBatch] = useState<OrganizeBatch | null>(
    null
  );
  const [scanPhashProgress, setScanPhashProgress] =
    useState<ScanPhashProgressEvent | null>(null);
  const [viewMode, setViewMode] = useState<LibraryViewMode>(() =>
    resolve_library_view_mode()
  );
  const applied_settings_defaults_ref = useRef(false);
  const loadFiles_ref = useRef<(draft: LibraryFilterDraft) => Promise<void>>(
    async () => {}
  );
  const refresh_timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clear_progress_timer = useRef<ReturnType<typeof setTimeout> | null>(
    null
  );
  const search_timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const filter_ref = useRef(filter);
  filter_ref.current = filter;
  const request_id_ref = useRef(0);
  const selection_scope_ref = useRef(library_selection_scope_key(filter));
  // Ignore library prop echoes that originated from this browser
  const last_external_library_ref = useRef(
    serialize_library_draft(normalize_library_draft(library))
  );

  const applyLibraryResult = useCallback(
    (result: LibraryQueryResult) => {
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
      const [tags, studios, settings] = await Promise.all([
        listTags(),
        listStudios(),
        getSettings(),
      ]);
      setAvailableTags(tags);
      setAvailableStudios(studios);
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
        let session_has_page_size = false;
        try {
          const raw = sessionStorage.getItem(library_filter_storage_key);
          session_has_page_size =
            !!raw && new URLSearchParams(raw).has("pageSize");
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
    async (draft: LibraryFilterDraft) => {
      const request_id = next_library_request_id(request_id_ref.current);
      request_id_ref.current = request_id;
      try {
        setLoading(true);
        setError(null);
        const [result] = await Promise.all([
          queryLibrary(draft_to_library_query(draft)),
          loadPendingCounts(draft, request_id),
        ]);
        if (
          !should_apply_library_response(request_id, request_id_ref.current)
        ) {
          return;
        }
        applyLibraryResult(result);
      } catch (err) {
        if (
          !should_apply_library_response(request_id, request_id_ref.current)
        ) {
          return;
        }
        setError(err instanceof Error ? err.message : "Failed to load files");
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
    const timer = window.setInterval(() => {
      if (document.hidden) return;
      getLibraryDataVersion()
        .then((version) => {
          const changed = last !== null && version !== last;
          last = version;
          if (changed) void loadFiles_ref.current(filter_ref.current);
        })
        .catch((err) => console.error("Failed to check for changes:", err));
    }, 5000);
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
      const query = hash.includes("?")
        ? hash.slice(hash.indexOf("?") + 1)
        : "";
      const params = new URLSearchParams(query);
      const incoming = normalize_library_draft(
        resolve_library_draft_from_hash(params, load_remembered_library_draft())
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

  const scheduleLibraryRefresh = useCallback(
    (label: string) => {
      if (refresh_timer.current) {
        clearTimeout(refresh_timer.current);
      }
      refresh_timer.current = setTimeout(() => {
        const request_id = next_library_request_id(request_id_ref.current);
        request_id_ref.current = request_id;
        const draft = filter_ref.current;
        // Refresh tags/studios after scan scrape or library updates (#136 N8)
        void loadFilterOptions();
        void Promise.all([
          queryLibrary(draft_to_library_query(draft)),
          loadPendingCounts(draft, request_id),
        ])
          .then(([result]) => {
            if (
              !should_apply_library_response(
                request_id,
                request_id_ref.current
              )
            ) {
              return;
            }
            applyLibraryResult(result);
          })
          .catch((err) => {
            if (
              should_apply_library_response(request_id, request_id_ref.current)
            ) {
              setLoading(false);
            }
            console.error(`Failed to refresh files during ${label}:`, err);
          });
      }, 250);
    },
    [applyLibraryResult, loadFilterOptions, loadPendingCounts]
  );

  useEffect(() => {
    let cancelled = false;
    let unlisten_scan: (() => void) | undefined;
    let unlisten_pipeline: (() => void) | undefined;
    let unlisten_cover: (() => void) | undefined;

    listen<ScanPhashProgressEvent>("scan-phash-progress", (event) => {
      const payload = event.payload;
      setScanPhashProgress(payload);
      scheduleLibraryRefresh("scan");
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
      scheduleLibraryRefresh("pipeline");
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
      scheduleLibraryRefresh("scan-cover");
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
      const ids = await listFilteredFileIds(
        draft_to_library_query(filter_ref.current)
      );
      selection_scope_ref.current = library_selection_scope_key(
        filter_ref.current
      );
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
      await Promise.all([
        loadFiles(filter_ref.current),
        loadFilterOptions(),
      ]);
    } catch (err) {
      setBatchMessage(
        `批次編輯失敗: ${err instanceof Error ? err.message : String(err)}`
      );
      throw err;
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
        `${label}：已排入 ${result.enqueued} 個任務（略過 ${result.skipped}）`
      );
      clearSelection();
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
    await loadFiles(filter_ref.current);
    const enqueued =
      result.outcome.kind === "ignored"
        ? result.outcome.pipelineEnqueued
        : false;
    setBatchMessage(resolve_success_message(action, fileId, enqueued));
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
    await loadFiles(filter_ref.current);
    const newPath =
      result.outcome.kind === "suffix" || result.outcome.kind === "overwrite"
        ? result.outcome.newPath
        : undefined;
    setBatchMessage(collision_success_message(action, fileId, newPath));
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
      !confirm(
        "對媒體庫中所有可整理檔案執行刮削 → 模板搬運 → 預覽？已完成步驟會自動略過。"
      )
    ) {
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await organizeEligibleFiles();
      setBatchMessage(
        `一鍵整理：已排入 ${result.enqueued} 個任務（略過 ${result.skipped}）`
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
        `批次整理完成：成功 ${result.moved}，略過 ${result.skipped}，計畫變更 ${result.planChanged}，失敗 ${result.failed}（batch #${result.batchId}）`
      );
      await loadFiles(filter_ref.current);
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
    if (!(await handle_confirm_batch_undo(undoableBatch?.id))) {
      return;
    }
    try {
      setBatchBusy(true);
      setBatchMessage(null);
      const result = await undoLastOrganizeBatch();
      const hint = result.hint ? ` — ${result.hint}` : "";
      setBatchMessage(
        `還原完成：成功 ${result.undone}，拒絕 ${result.refused}（batch #${result.batchId}，狀態 ${result.batch.status}）${hint}`
      );
      await loadFiles(filter_ref.current);
      await refreshUndoable();
    } catch (err) {
      setBatchMessage(
        `還原失敗: ${err instanceof Error ? err.message : String(err)}`
      );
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

  return (
    <div className="p-6">
      <div className="mb-4 flex flex-wrap justify-between items-center gap-2">
        <h2 className="text-2xl font-bold text-gray-900">影片庫</h2>
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            onClick={() => void handlePreviewOrganize()}
            disabled={batchBusy}
            className="px-4 py-2 bg-teal-600 text-white rounded hover:bg-teal-700 disabled:bg-gray-400"
          >
            整理預覽
          </button>
          <button
            type="button"
            onClick={() => void handleConfirmOrganize()}
            disabled={
              batchBusy || !organizePreview || organizePreview.moveCount === 0
            }
            className="px-4 py-2 bg-teal-800 text-white rounded hover:bg-teal-900 disabled:bg-gray-400"
          >
            確認執行
          </button>
          <button
            type="button"
            onClick={() => void handleUndoLastBatch()}
            disabled={batchBusy || !undoableBatch}
            className="px-4 py-2 bg-rose-600 text-white rounded hover:bg-rose-700 disabled:bg-gray-400"
            title={
              undoableBatch
                ? `還原批次 #${undoableBatch.id}`
                : "尚無可還原批次"
            }
          >
            還原上一批
          </button>
          <button
            type="button"
            onClick={() => void handleOneClickOrganize()}
            disabled={batchBusy}
            className="px-4 py-2 bg-indigo-600 text-white rounded hover:bg-indigo-700 disabled:bg-gray-400"
          >
            一鍵整理
          </button>
          <button
            onClick={() => {
              void loadFiles(filter_ref.current);
              void loadFilterOptions();
              void refreshUndoable();
            }}
            className="px-4 py-2 bg-blue-500 text-white rounded hover:bg-blue-600"
          >
            重新整理
          </button>
        </div>
      </div>

      <div className="mb-4 space-y-3 rounded-lg bg-white p-3 shadow">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm text-gray-600">待處理</span>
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
          {filter.pendingKind !== null && (
            <button
              type="button"
              onClick={() => setPendingKind(null)}
              className="px-2 py-1 text-xs text-gray-600 underline"
            >
              離開待處理
            </button>
          )}
        </div>
        {filter.pathPrefix.trim() ? (
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm text-gray-600">資料夾</span>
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
          </div>
        ) : null}
        <div className="flex flex-wrap items-center gap-2">
          <input
            type="search"
            value={titleInput}
            onChange={(e) => onTitleInputChange(e.target.value)}
            placeholder="搜尋標題或檔名"
            className="min-w-[12rem] flex-1 rounded border border-gray-300 px-3 py-1.5 text-sm"
          />
          <select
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
            {filter.pathPrefix &&
            !scanRoots.includes(filter.pathPrefix) ? (
              <option value={filter.pathPrefix}>{filter.pathPrefix}</option>
            ) : null}
          </select>
          <select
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
          <select
            value={filter.sortBy}
            onChange={(e) =>
              applyFilterPatch({
                sortBy: e.target.value as LibraryFilterDraft["sortBy"],
                page: 1,
              })
            }
            className="rounded border border-gray-300 px-2 py-1.5 text-sm"
          >
            {library_sort_options.map((opt) => (
              <option key={opt.value} value={opt.value}>
                排序：{opt.label}
              </option>
            ))}
          </select>
          <select
            value={filter.sortDir}
            onChange={(e) =>
              applyFilterPatch({
                sortDir: e.target.value as LibraryFilterDraft["sortDir"],
                page: 1,
              })
            }
            className="rounded border border-gray-300 px-2 py-1.5 text-sm"
          >
            <option value="desc">降序</option>
            <option value="asc">升序</option>
          </select>
          <button
            type="button"
            onClick={clearFilters}
            disabled={!filtersActive}
            className="px-3 py-1.5 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
          >
            清除條件
          </button>
        </div>
        <AdvancedFilters
          filter={filter}
          onChange={(patch) => applyFilterPatch({ ...patch, page: 1 })}
        />
        <SmartListBar filter={filter} onOpen={replaceFilter} />
        {availableTags.length > 0 && (
          <div className="flex flex-wrap gap-1">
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
        <div className="flex flex-wrap items-center justify-between gap-2 text-sm text-gray-600">
          <span>
            共 {total} 筆，本頁 {files.length} 筆（第 {filter.page} /{" "}
            {totalPages} 頁）
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={filter.page <= 1 || loading}
              onClick={() =>
                applyFilterPatch({ page: Math.max(1, filter.page - 1) })
              }
              className="px-3 py-1 bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
            >
              上一頁
            </button>
            <button
              type="button"
              disabled={filter.page >= totalPages || loading}
              onClick={() => applyFilterPatch({ page: filter.page + 1 })}
              className="px-3 py-1 bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
            >
              下一頁
            </button>
            <select
              value={filter.pageSize}
              onChange={(e) =>
                applyFilterPatch({
                  pageSize: Number(e.target.value) || 40,
                  page: 1,
                })
              }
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
      </div>

      {organizePreview && (
        <div className="mb-4 max-h-56 overflow-y-auto rounded-lg bg-white p-3 shadow text-sm">
          <div className="mb-2 font-medium text-gray-800">
            整理預覽（唯讀）— 可搬 {organizePreview.moveCount}／略過{" "}
            {organizePreview.skipCount}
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

      <div className="mb-4 flex flex-wrap items-center gap-2 rounded-lg bg-white p-3 shadow">
        <span className="text-sm text-gray-600" data-testid="library-selection-count">
          已選 {selected.size}／篩選 {total}（本頁 {files.length}）
        </span>
        <button
          type="button"
          onClick={selectAll}
          disabled={files.length === 0}
          className="px-3 py-1 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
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
          className="px-3 py-1 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
          data-testid="library-select-filtered"
        >
          全選目前篩選
        </button>
        <button
          type="button"
          onClick={clearSelection}
          className="px-3 py-1 text-sm bg-gray-100 rounded hover:bg-gray-200"
          data-testid="library-clear-selection"
        >
          清除選取
        </button>
        <span className="mx-1 h-4 w-px bg-gray-200" />
        <button
          type="button"
          disabled={batchBusy || selected.size === 0}
          onClick={() => setBatchEditOpen(true)}
          className="px-3 py-1 text-sm bg-sky-600 text-white rounded hover:bg-sky-700 disabled:bg-gray-400"
          data-testid="library-batch-edit"
        >
          批次編輯
        </button>
        <button
          type="button"
          disabled={batchBusy || selected.size === 0}
          onClick={() =>
            void runBatch("批量刮削", {
              enableScrape: true,
              enableMove: false,
              enablePreview: false,
            })
          }
          className="px-3 py-1 text-sm bg-green-600 text-white rounded hover:bg-green-700 disabled:bg-gray-400"
        >
          批量刮削
        </button>
        <button
          type="button"
          disabled={batchBusy || selected.size === 0}
          onClick={() =>
            void runBatch("批量預覽", {
              enableScrape: false,
              enableMove: false,
              enablePreview: true,
            })
          }
          className="px-3 py-1 text-sm bg-purple-600 text-white rounded hover:bg-purple-700 disabled:bg-gray-400"
        >
          批量預覽
        </button>
        <button
          type="button"
          disabled={batchBusy || selected.size === 0}
          onClick={() =>
            void runBatch("批量整理", {
              enableScrape: true,
              enableMove: true,
              enablePreview: true,
            })
          }
          className="px-3 py-1 text-sm bg-amber-600 text-white rounded hover:bg-amber-700 disabled:bg-gray-400"
        >
          批量整理／搬運
        </button>
        {batchBusy && <span className="text-sm text-gray-500">排程中...</span>}
        <span className="mx-1 h-4 w-px bg-gray-200" />
        <span className="text-sm text-gray-600">檢視</span>
        <div
          className="inline-flex rounded border border-gray-200 overflow-hidden"
          role="group"
          aria-label="片庫檢視模式"
          data-testid="library-view-mode-switcher"
        >
          {library_view_mode_options.map((opt) => {
            const pressed = viewMode === opt.value;
            return (
              <button
                key={opt.value}
                type="button"
                onClick={() => setLibraryViewMode(opt.value)}
                aria-pressed={pressed}
                aria-label={opt.aria_label}
                data-testid={`library-view-mode-${opt.value}`}
                className={`px-3 py-1 text-sm ${
                  pressed
                    ? "bg-blue-600 text-white"
                    : "bg-white text-gray-700 hover:bg-gray-50"
                }`}
              >
                {opt.label}
              </button>
            );
          })}
        </div>
      </div>

      {batchMessage && (
        <p className="mb-4 text-sm text-gray-700">{batchMessage}</p>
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
          className="grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4"
          data-testid="library-view-grid"
        >
          {files.map((item) => {
            const checked = selected.has(item.file.id);
            return (
              <div key={item.file.id} className="relative">
                <label className="absolute left-2 top-2 z-10 flex items-center gap-1 rounded bg-white/90 px-2 py-1 text-xs shadow">
                  <input
                    type="checkbox"
                    checked={checked}
                    onChange={() => toggleSelect(item.file.id)}
                  />
                  選取
                </label>
                <VideoCard
                  fileWithMetadata={item}
                  onOpen={
                    onOpenFile
                      ? () => onOpenFile(item.file.id)
                      : undefined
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
              onOpen={
                onOpenFile ? () => onOpenFile(item.file.id) : undefined
              }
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
          className="grid grid-cols-3 sm:grid-cols-4 md:grid-cols-6 lg:grid-cols-8 xl:grid-cols-10 gap-1.5"
          data-testid="library-view-wall"
        >
          {files.map((item) => (
            <VideoWallTile
              key={item.file.id}
              fileWithMetadata={item}
              selected={selected.has(item.file.id)}
              onToggleSelect={() => toggleSelect(item.file.id)}
              onOpen={
                onOpenFile ? () => onOpenFile(item.file.id) : undefined
              }
              onResolveSuspected={handleResolveSuspected}
              onResolvePathCollision={handleResolvePathCollision}
              resolveBusy={resolveBusyId === item.file.id}
              scanPhashProgress={scanPhashProgress}
            />
          ))}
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
