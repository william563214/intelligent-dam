import type {
  LibraryPendingCounts,
  LibraryPendingKind,
  LibraryQuery,
  LibrarySortDir,
  LibrarySortField,
} from "../types";

export const library_default_page_size = 40;

export const library_sort_options: {
  value: LibrarySortField;
  label: string;
}[] = [
  { value: "createdAt", label: "匯入時間" },
  { value: "title", label: "標題" },
  { value: "path", label: "路徑" },
  { value: "size", label: "檔案大小" },
  { value: "rating", label: "評分" },
  { value: "playCount", label: "播放次數" },
  { value: "lastPlayedAt", label: "上次觀看" },
];

export const library_status_options: { value: string; label: string }[] = [
  { value: "", label: "全部狀態" },
  { value: "ready", label: "就緒" },
  { value: "processing", label: "處理中" },
  { value: "scrape_failed", label: "刮削失敗" },
  { value: "missing", label: "檔案缺失" },
  { value: "suspected_duplicate", label: "疑似重複" },
  { value: "path_collision", label: "路徑碰撞" },
];

export const library_metadata_options: {
  value: "" | "yes" | "no";
  label: string;
}[] = [
  { value: "", label: "Metadata 不限" },
  { value: "yes", label: "有 Metadata" },
  { value: "no", label: "無 Metadata" },
];

/** #134 pending filter chips (all + 6 kinds) */
export const library_pending_kind_options: {
  value: LibraryPendingKind;
  label: string;
  count_key: keyof LibraryPendingCounts;
}[] = [
  { value: "all", label: "全部待處理", count_key: "all" },
  { value: "review", label: "待複核", count_key: "review" },
  { value: "candidates", label: "多筆候選", count_key: "candidates" },
  { value: "scrapeFailed", label: "刮削失敗", count_key: "scrapeFailed" },
  {
    value: "suspectedDuplicate",
    label: "疑似重複",
    count_key: "suspectedDuplicate",
  },
  { value: "pathCollision", label: "路徑碰撞", count_key: "pathCollision" },
  { value: "missing", label: "檔案缺失", count_key: "missing" },
];

export const empty_library_pending_counts = (): LibraryPendingCounts => ({
  all: 0,
  review: 0,
  candidates: 0,
  scrapeFailed: 0,
  suspectedDuplicate: 0,
  pathCollision: 0,
  missing: 0,
});

export interface LibraryFilterDraft {
  titleContains: string;
  status: string;
  studio: string;
  pathPrefix: string;
  hasMetadata: "" | "yes" | "no";
  tagIds: number[];
  /** null = not in pending mode */
  pendingKind: LibraryPendingKind | null;
  sortBy: LibrarySortField;
  sortDir: LibrarySortDir;
  page: number;
  pageSize: number;
}

export function default_library_filter_draft(
  pageSize = library_default_page_size
): LibraryFilterDraft {
  return {
    titleContains: "",
    status: "",
    studio: "",
    pathPrefix: "",
    hasMetadata: "",
    tagIds: [],
    pendingKind: null,
    sortBy: "createdAt",
    sortDir: "desc",
    page: 1,
    pageSize,
  };
}

export function library_filters_active(draft: LibraryFilterDraft): boolean {
  return (
    draft.titleContains.trim() !== "" ||
    draft.status !== "" ||
    draft.studio !== "" ||
    draft.pathPrefix !== "" ||
    draft.hasMetadata !== "" ||
    draft.tagIds.length > 0 ||
    draft.pendingKind !== null
  );
}

export function draft_to_library_query(draft: LibraryFilterDraft): LibraryQuery {
  const hasMetadata =
    draft.hasMetadata === "yes"
      ? true
      : draft.hasMetadata === "no"
        ? false
        : null;

  return {
    titleContains: draft.titleContains.trim() || null,
    status: draft.status || null,
    studio: draft.studio.trim() || null,
    pathPrefix: draft.pathPrefix.trim() || null,
    hasMetadata,
    tagIds: [...draft.tagIds],
    pendingKind: draft.pendingKind,
    sortBy: draft.sortBy,
    sortDir: draft.sortDir,
    page: draft.page,
    pageSize: draft.pageSize,
  };
}

/** Query for counts ignores pendingKind so chips stay consistent with other filters */
export function draft_to_pending_counts_query(
  draft: LibraryFilterDraft
): LibraryQuery {
  const query = draft_to_library_query(draft);
  return {
    ...query,
    pendingKind: null,
    page: null,
    pageSize: null,
  };
}

export function library_empty_message(
  total: number,
  filtersActive: boolean,
  pendingKind: LibraryPendingKind | null = null
): string | null {
  if (total > 0) return null;
  if (pendingKind !== null) {
    return "目前沒有符合「待處理」條件的檔案，可切換類型或清除條件後重試";
  }
  if (filtersActive) {
    return "沒有符合目前篩選條件的檔案，可清除條件後重試";
  }
  return "尚無檔案，請先掃描目錄";
}

/** Chip label with count; zero stays visible without implying open work */
export function library_pending_chip_label(
  label: string,
  count: number
): string {
  return `${label}（${count}）`;
}

export function library_pending_chip_class(
  active: boolean,
  count: number
): string {
  if (active) {
    return "bg-slate-800 text-white border-slate-800";
  }
  if (count === 0) {
    return "bg-gray-50 text-gray-400 border-gray-200";
  }
  return "bg-white text-gray-700 border-gray-300 hover:bg-gray-50";
}

export function library_total_pages(total: number, pageSize: number): number {
  if (pageSize <= 0) return 1;
  return Math.max(1, Math.ceil(total / pageSize));
}

export function toggle_tag_id(selected: number[], tagId: number): number[] {
  if (selected.includes(tagId)) {
    return selected.filter((id) => id !== tagId);
  }
  return [...selected, tagId];
}

/** Incrementing request id so stale library responses can be dropped */
export function next_library_request_id(current: number): number {
  return current + 1;
}

/** Only the latest in-flight library request may apply its response */
export function should_apply_library_response(
  response_id: number,
  latest_id: number
): boolean {
  return response_id === latest_id;
}

/** Tracks latest request id + loading for library query races */
export interface LibraryRequestGate {
  latest_id: number;
  loading: boolean;
}

export function begin_library_request(
  gate: LibraryRequestGate,
  set_loading = true
): { request_id: number; gate: LibraryRequestGate } {
  const request_id = next_library_request_id(gate.latest_id);
  return {
    request_id,
    gate: {
      latest_id: request_id,
      loading: set_loading ? true : gate.loading,
    },
  };
}

/** Apply a successful response; clears loading when this id is still latest */
export function finish_library_request_success(
  gate: LibraryRequestGate,
  response_id: number
): LibraryRequestGate | null {
  if (!should_apply_library_response(response_id, gate.latest_id)) {
    return null;
  }
  return { ...gate, loading: false };
}

/** Apply a failed response; clears loading when this id is still latest */
export function finish_library_request_failure(
  gate: LibraryRequestGate,
  response_id: number
): LibraryRequestGate | null {
  if (!should_apply_library_response(response_id, gate.latest_id)) {
    return null;
  }
  return { ...gate, loading: false };
}

/**
 * Refresh the library when a pipeline run finishes so new covers / sprites appear.
 * Intermediate step events are ignored; `done` is emitted after DB writes.
 */
export function should_refresh_library_on_pipeline_progress(
  step: string,
  _status?: string
): boolean {
  return step === "done";
}

/** Refresh when background scan cover extraction finishes */
export function should_refresh_library_on_scan_cover_progress(
  phase: string
): boolean {
  return phase === "finished" || phase === "failed";
}
