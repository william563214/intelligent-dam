import type {
  LibraryHealthKind,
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

/** Rating / media / watch-history filters; null, "" and false mean "any" */
export interface AdvancedFilterDraft {
  minRating: number | null;
  unrated: boolean;
  minLongSide: number | null;
  maxLongSide: number | null;
  videoCodec: string;
  minDuration: number | null;
  maxDuration: number | null;
  minSize: number | null;
  maxSize: number | null;
  played: "" | "yes" | "no";
  notPlayedDays: number | null;
  health: LibraryHealthKind | "";
}

export const library_health_options: {
  value: LibraryHealthKind;
  label: string;
}[] = [
  { value: "missingCover", label: "缺封面" },
  { value: "missingDetails", label: "缺影片資料" },
  { value: "missingPreview", label: "缺預覽圖" },
  { value: "unreadable", label: "無法讀取影音資訊" },
];

export const numeric_advanced_filters = [
  "minRating",
  "minLongSide",
  "maxLongSide",
  "minDuration",
  "maxDuration",
  "minSize",
  "maxSize",
  "notPlayedDays",
] as const satisfies readonly (keyof AdvancedFilterDraft)[];

export function default_advanced_filters(): AdvancedFilterDraft {
  return {
    minRating: null,
    unrated: false,
    minLongSide: null,
    maxLongSide: null,
    videoCodec: "",
    minDuration: null,
    maxDuration: null,
    minSize: null,
    maxSize: null,
    played: "",
    notPlayedDays: null,
    health: "",
  };
}

export function count_advanced_filters(
  draft: Partial<AdvancedFilterDraft>
): number {
  const numeric = numeric_advanced_filters.filter(
    (key) => draft[key] != null
  ).length;
  return (
    numeric +
    Number(Boolean(draft.unrated)) +
    Number(Boolean(draft.videoCodec?.trim())) +
    Number(Boolean(draft.played)) +
    Number(Boolean(draft.health))
  );
}

/** Long-side thresholds so cropped widescreen (3840x1600) still counts as 4K */
export const library_resolution_options: {
  value: string;
  label: string;
  minLongSide: number | null;
  maxLongSide: number | null;
}[] = [
  { value: "", label: "解析度不限", minLongSide: null, maxLongSide: null },
  { value: "4k", label: "4K 以上", minLongSide: 3200, maxLongSide: null },
  { value: "1080p", label: "1080p 以上", minLongSide: 1800, maxLongSide: null },
  { value: "720p", label: "720p 以上", minLongSide: 1200, maxLongSide: null },
  { value: "low", label: "低於 720p", minLongSide: null, maxLongSide: 1200 },
];

export interface LibraryFilterDraft extends AdvancedFilterDraft {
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
    ...default_advanced_filters(),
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
    draft.pendingKind !== null ||
    count_advanced_filters(draft) > 0
  );
}

export interface LibraryFilterChip {
  key: string;
  label: string;
  /** Patch that removes just this condition */
  clear: Partial<LibraryFilterDraft>;
}

/** Applied conditions, except the search text, folder and inbox kind that show elsewhere */
export function library_filter_chips(
  draft: LibraryFilterDraft,
  tags: { id: number; name: string }[]
): LibraryFilterChip[] {
  const chips: LibraryFilterChip[] = [];
  const add = (
    key: string,
    label: string,
    clear: Partial<LibraryFilterDraft>
  ) => chips.push({ key, label, clear });
  const option = (options: { value: string; label: string }[], value: string) =>
    options.find((opt) => opt.value === value)?.label ?? value;
  const range = (
    name: string,
    unit: string,
    scale: number,
    min: number | null,
    max: number | null
  ) => {
    const shown = (value: number) => Number((value / scale).toFixed(2));
    if (min != null && max != null) {
      return `${name} ${shown(min)}–${shown(max)} ${unit}`;
    }
    return min != null
      ? `${name}至少 ${shown(min)} ${unit}`
      : `${name}最多 ${shown(max ?? 0)} ${unit}`;
  };

  if (draft.status) {
    add("status", option(library_status_options, draft.status), { status: "" });
  }
  if (draft.studio) add("studio", draft.studio, { studio: "" });
  if (draft.hasMetadata) {
    add("meta", option(library_metadata_options, draft.hasMetadata), {
      hasMetadata: "",
    });
  }
  for (const id of draft.tagIds) {
    add(`tag-${id}`, tags.find((tag) => tag.id === id)?.name ?? `標籤 #${id}`, {
      tagIds: draft.tagIds.filter((other) => other !== id),
    });
  }
  if (draft.unrated) add("unrated", "未評分", { unrated: false });
  if (draft.minRating != null) {
    add(
      "rating",
      draft.minRating === 5 ? "5 星" : `${draft.minRating} 星以上`,
      { minRating: null }
    );
  }
  if (draft.minLongSide != null || draft.maxLongSide != null) {
    const known = library_resolution_options.find(
      (opt) =>
        opt.minLongSide === draft.minLongSide &&
        opt.maxLongSide === draft.maxLongSide
    );
    add(
      "resolution",
      known?.label ??
        range("長邊", "px", 1, draft.minLongSide, draft.maxLongSide),
      { minLongSide: null, maxLongSide: null }
    );
  }
  if (draft.videoCodec) add("codec", draft.videoCodec, { videoCodec: "" });
  if (draft.played) {
    add("played", draft.played === "yes" ? "看過" : "沒看過", { played: "" });
  }
  if (draft.notPlayedDays != null) {
    add("notPlayed", `至少 ${draft.notPlayedDays} 天未看`, {
      notPlayedDays: null,
    });
  }
  if (draft.minDuration != null || draft.maxDuration != null) {
    add(
      "duration",
      range("片長", "分", 60, draft.minDuration, draft.maxDuration),
      { minDuration: null, maxDuration: null }
    );
  }
  if (draft.minSize != null || draft.maxSize != null) {
    add("size", range("大小", "GB", 1024 ** 3, draft.minSize, draft.maxSize), {
      minSize: null,
      maxSize: null,
    });
  }
  if (draft.health) {
    add("health", option(library_health_options, draft.health), { health: "" });
  }
  return chips;
}

function yes_no_to_bool(value: "" | "yes" | "no"): boolean | null {
  return value === "" ? null : value === "yes";
}

function bool_to_yes_no(value: boolean | null | undefined): "" | "yes" | "no" {
  return value == null ? "" : value ? "yes" : "no";
}

export function draft_to_library_query(
  draft: LibraryFilterDraft
): LibraryQuery {
  return {
    titleContains: draft.titleContains.trim() || null,
    status: draft.status || null,
    studio: draft.studio.trim() || null,
    pathPrefix: draft.pathPrefix.trim() || null,
    hasMetadata: yes_no_to_bool(draft.hasMetadata),
    tagIds: [...draft.tagIds],
    pendingKind: draft.pendingKind,
    minRating: draft.minRating,
    unrated: draft.unrated || null,
    minLongSide: draft.minLongSide,
    maxLongSide: draft.maxLongSide,
    videoCodec: draft.videoCodec.trim() || null,
    minDuration: draft.minDuration,
    maxDuration: draft.maxDuration,
    minSize: draft.minSize,
    maxSize: draft.maxSize,
    played: yes_no_to_bool(draft.played),
    notPlayedDays: draft.notPlayedDays,
    health: draft.health || null,
    sortBy: draft.sortBy,
    sortDir: draft.sortDir,
    page: draft.page,
    pageSize: draft.pageSize,
  };
}

/** Inverse of draft_to_library_query, used to open a smart list */
export function library_query_to_draft(
  query: LibraryQuery,
  pageSize = library_default_page_size
): LibraryFilterDraft {
  const base = default_library_filter_draft(pageSize);
  return {
    ...base,
    titleContains: query.titleContains ?? "",
    status: query.status ?? "",
    studio: query.studio ?? "",
    pathPrefix: query.pathPrefix ?? "",
    hasMetadata: bool_to_yes_no(query.hasMetadata),
    tagIds: [...(query.tagIds ?? [])],
    pendingKind: query.pendingKind ?? null,
    minRating: query.minRating ?? null,
    unrated: query.unrated ?? false,
    minLongSide: query.minLongSide ?? null,
    maxLongSide: query.maxLongSide ?? null,
    videoCodec: query.videoCodec ?? "",
    minDuration: query.minDuration ?? null,
    maxDuration: query.maxDuration ?? null,
    minSize: query.minSize ?? null,
    maxSize: query.maxSize ?? null,
    played: bool_to_yes_no(query.played),
    notPlayedDays: query.notPlayedDays ?? null,
    health: query.health ?? "",
    sortBy: query.sortBy ?? base.sortBy,
    sortDir: query.sortDir ?? base.sortDir,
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
    return "bg-blue-600 text-white border-blue-600";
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
