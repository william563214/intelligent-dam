import {
  default_library_filter_draft,
  library_health_options,
  numeric_advanced_filters,
  type LibraryFilterDraft,
} from "./libraryQuery";
import type {
  LibraryPendingKind,
  LibrarySortDir,
  LibrarySortField,
} from "../types";
import { confirm_discard_changes, has_unsaved_changes } from "./unsavedChanges";

export type AppTab =
  | "browser"
  | "organize"
  | "errors"
  | "settings"
  | "tags"
  | "studios"
  | "actors"
  | "folders"
  | "duplicates"
  | "health"
  | "releases"
  | "taste"
  | "wall";

export type FileDetailTab = "overview" | "file" | "metadata";

export type AppRoute =
  | { kind: "tab"; tab: AppTab; library: LibraryFilterDraft }
  | {
      kind: "file";
      fileId: number;
      detailTab: FileDetailTab;
      library: LibraryFilterDraft;
    };

export const library_filter_storage_key = "idam.libraryFilter";

const app_tabs: AppTab[] = [
  "browser",
  "organize",
  "errors",
  "settings",
  "tags",
  "studios",
  "actors",
  "folders",
  "duplicates",
  "health",
  "releases",
  "taste",
  "wall",
];
const detail_tabs: FileDetailTab[] = ["overview", "file", "metadata"];
const sort_fields: LibrarySortField[] = [
  "createdAt",
  "title",
  "path",
  "size",
  "rating",
  "playCount",
  "lastPlayedAt",
];
const sort_dirs: LibrarySortDir[] = ["asc", "desc"];

/** Query keys that count as library filter state in the hash */
export const library_filter_query_keys = [
  "q",
  "status",
  "studio",
  "path",
  "meta",
  "tags",
  "pending",
  ...numeric_advanced_filters,
  "unrated",
  "codec",
  "played",
  "health",
  "sortBy",
  "sortDir",
  "page",
  "pageSize",
] as const;

const pending_kinds: LibraryPendingKind[] = [
  "all",
  "review",
  "candidates",
  "scrapeFailed",
  "suspectedDuplicate",
  "pathCollision",
  "missing",
];

function is_app_tab(value: string): value is AppTab {
  return (app_tabs as string[]).includes(value);
}

function is_detail_tab(value: string): value is FileDetailTab {
  return (detail_tabs as string[]).includes(value);
}

function is_sort_field(value: string): value is LibrarySortField {
  return (sort_fields as string[]).includes(value);
}

function is_sort_dir(value: string): value is LibrarySortDir {
  return (sort_dirs as string[]).includes(value);
}

function is_pending_kind(value: string): value is LibraryPendingKind {
  return (pending_kinds as string[]).includes(value);
}

function parse_number_list(raw: string | null): number[] {
  if (!raw) return [];
  return raw
    .split(",")
    .map((part) => Number(part.trim()))
    .filter((n) => Number.isSafeInteger(n) && n > 0)
    .map((n) => Math.trunc(n));
}

function parse_yes_no(raw: string | null): "" | "yes" | "no" {
  if (raw === "yes" || raw === "no") return raw;
  return "";
}

/** True when the hash query carries any library filter key */
export function search_has_library_filters(params: URLSearchParams): boolean {
  return library_filter_query_keys.some((key) => params.has(key));
}

/** Parse library filter draft from URLSearchParams onto a base draft */
export function library_draft_from_search(
  params: URLSearchParams,
  fallback = default_library_filter_draft()
): LibraryFilterDraft {
  const draft = { ...fallback, tagIds: [...fallback.tagIds] };
  const title = params.get("q");
  if (title != null) draft.titleContains = title;
  const status = params.get("status");
  if (status != null) draft.status = status;
  const studio = params.get("studio");
  if (studio != null) draft.studio = studio;
  const pathPrefix = params.get("path");
  if (pathPrefix != null) draft.pathPrefix = pathPrefix;
  const meta = params.get("meta");
  if (meta != null) draft.hasMetadata = parse_yes_no(meta);
  const tags = params.get("tags");
  if (tags != null) draft.tagIds = parse_number_list(tags);
  const pending = params.get("pending");
  if (pending != null) {
    draft.pendingKind = is_pending_kind(pending) ? pending : null;
  }
  for (const key of numeric_advanced_filters) {
    const raw = params.get(key);
    if (raw == null) continue;
    const value = Number(raw);
    draft[key] = raw !== "" && Number.isFinite(value) && value >= 0 ? value : null;
  }
  const unrated = params.get("unrated");
  if (unrated != null) draft.unrated = unrated === "1";
  const codec = params.get("codec");
  if (codec != null) draft.videoCodec = codec;
  const played = params.get("played");
  if (played != null) draft.played = parse_yes_no(played);
  const health = params.get("health");
  if (health != null) {
    draft.health =
      library_health_options.find((opt) => opt.value === health)?.value ?? "";
  }
  const sortBy = params.get("sortBy");
  if (sortBy && is_sort_field(sortBy)) draft.sortBy = sortBy;
  const sortDir = params.get("sortDir");
  if (sortDir && is_sort_dir(sortDir)) draft.sortDir = sortDir;
  const page = Number(params.get("page") || "");
  if (Number.isSafeInteger(page) && page >= 1) draft.page = Math.trunc(page);
  const pageSize = Number(params.get("pageSize") || "");
  if (Number.isSafeInteger(pageSize) && pageSize >= 1) {
    draft.pageSize = Math.trunc(pageSize);
  }
  if (draft.pendingKind === undefined) {
    draft.pendingKind = fallback.pendingKind ?? null;
  }
  return draft;
}

/**
 * Resolve library draft from hash params vs remembered session state
 * Any library filter key in the hash means the whole draft comes from hash
 * otherwise the remembered draft is used as-is
 */
export function resolve_library_draft_from_hash(
  params: URLSearchParams,
  remembered: LibraryFilterDraft
): LibraryFilterDraft {
  if (!search_has_library_filters(params)) {
    return {
      ...remembered,
      tagIds: [...remembered.tagIds],
    };
  }
  return library_draft_from_search(params, default_library_filter_draft());
}

/** Serialize library filter draft into URLSearchParams (omit defaults) */
export function library_draft_to_search(
  draft: LibraryFilterDraft,
  defaults = default_library_filter_draft()
): URLSearchParams {
  const params = new URLSearchParams();
  if (draft.titleContains.trim()) params.set("q", draft.titleContains.trim());
  if (draft.status) params.set("status", draft.status);
  if (draft.studio.trim()) params.set("studio", draft.studio.trim());
  if (draft.pathPrefix.trim()) params.set("path", draft.pathPrefix.trim());
  if (draft.hasMetadata) params.set("meta", draft.hasMetadata);
  if (draft.tagIds.length > 0) params.set("tags", draft.tagIds.join(","));
  if (draft.pendingKind) params.set("pending", draft.pendingKind);
  for (const key of numeric_advanced_filters) {
    const value = draft[key];
    if (value != null) params.set(key, String(value));
  }
  if (draft.unrated) params.set("unrated", "1");
  if (draft.videoCodec?.trim()) params.set("codec", draft.videoCodec.trim());
  if (draft.played) params.set("played", draft.played);
  if (draft.health) params.set("health", draft.health);
  if (draft.sortBy !== defaults.sortBy) params.set("sortBy", draft.sortBy);
  if (draft.sortDir !== defaults.sortDir) params.set("sortDir", draft.sortDir);
  if (draft.page !== defaults.page) params.set("page", String(draft.page));
  if (draft.pageSize !== defaults.pageSize) {
    params.set("pageSize", String(draft.pageSize));
  }
  return params;
}

export function serialize_library_draft(draft: LibraryFilterDraft): string {
  return library_draft_to_search(draft).toString();
}

export function parse_library_draft_string(
  raw: string | null | undefined
): LibraryFilterDraft {
  if (!raw) return default_library_filter_draft();
  return library_draft_from_search(new URLSearchParams(raw));
}

export function remember_library_draft(draft: LibraryFilterDraft): void {
  try {
    sessionStorage.setItem(library_filter_storage_key, serialize_library_draft(draft));
  } catch {
    // ignore quota / private mode
  }
}

export function load_remembered_library_draft(): LibraryFilterDraft {
  try {
    return parse_library_draft_string(
      sessionStorage.getItem(library_filter_storage_key)
    );
  } catch {
    return default_library_filter_draft();
  }
}

/**
 * What an address without filter keys means once the app is running: everything.
 * Only the page size stays, because the address leaves it out too.
 */
export function bare_hash_library_draft(): LibraryFilterDraft {
  return default_library_filter_draft(load_remembered_library_draft().pageSize);
}

function strip_hash_prefix(hash: string): string {
  const raw = hash.startsWith("#") ? hash.slice(1) : hash;
  return raw.startsWith("/") ? raw : `/${raw}`;
}

function browser_route(library: LibraryFilterDraft): AppRoute {
  return { kind: "tab", tab: "browser", library };
}

/** Parse location.hash into an AppRoute */
export function parse_app_route(
  hash: string,
  remembered = default_library_filter_draft()
): AppRoute {
  const stripped = strip_hash_prefix(hash || "#/");
  let url: URL;
  try {
    url = new URL(stripped, "https://idam.local");
  } catch {
    return browser_route({
      ...remembered,
      tagIds: [...remembered.tagIds],
    });
  }

  const path = url.pathname.replace(/\/+$/, "") || "/";
  const library = resolve_library_draft_from_hash(url.searchParams, remembered);

  const file_match = path.match(/^\/files\/(\d+)$/);
  if (file_match) {
    const fileId = Number(file_match[1]);
    if (!Number.isSafeInteger(fileId) || fileId <= 0) {
      return browser_route(library);
    }
    const tab_raw = url.searchParams.get("tab") || "overview";
    const detailTab = is_detail_tab(tab_raw) ? tab_raw : "overview";
    return { kind: "file", fileId, detailTab, library };
  }

  if (path === "/organize") {
    return { kind: "tab", tab: "organize", library };
  }
  if (path === "/errors") {
    return { kind: "tab", tab: "errors", library };
  }
  if (path === "/settings") {
    return { kind: "tab", tab: "settings", library };
  }
  if (path === "/tags") {
    return { kind: "tab", tab: "tags", library };
  }
  if (path === "/studios") {
    return { kind: "tab", tab: "studios", library };
  }
  if (path === "/actors") {
    return { kind: "tab", tab: "actors", library };
  }
  if (path === "/folders") {
    return { kind: "tab", tab: "folders", library };
  }
  if (path === "/" || path === "/library" || path === "/browser") {
    return { kind: "tab", tab: "browser", library };
  }
  if (is_app_tab(path.slice(1))) {
    return { kind: "tab", tab: path.slice(1) as AppTab, library };
  }
  return browser_route(library);
}

/** Build a hash string (including #) for an AppRoute */
export function format_app_route(route: AppRoute): string {
  if (route.kind === "file") {
    const params = library_draft_to_search(route.library);
    if (route.detailTab !== "overview") {
      params.set("tab", route.detailTab);
    }
    const qs = params.toString();
    return qs ? `#/files/${route.fileId}?${qs}` : `#/files/${route.fileId}`;
  }

  const params = library_draft_to_search(route.library);
  const qs = params.toString();
  if (route.tab === "browser") {
    return qs ? `#/?${qs}` : "#/";
  }
  return qs ? `#/${route.tab}?${qs}` : `#/${route.tab}`;
}

/** Which page a route shows, whatever its filter or tab */
export function page_key_of(route: AppRoute): string {
  return route.kind === "file" ? `file/${route.fileId}` : route.tab;
}

export function navigate_app_route(route: AppRoute, replace = false): void {
  const next = format_app_route(route);
  if (window.location.hash === next) {
    return;
  }
  if (replace) {
    const url = `${window.location.pathname}${window.location.search}${next}`;
    window.history.replaceState(null, "", url);
    window.dispatchEvent(new HashChangeEvent("hashchange"));
  } else if (
    has_unsaved_changes() &&
    page_key_of(route) !== page_key_of(parse_app_route(window.location.hash))
  ) {
    void confirm_discard_changes().then((leave) => {
      if (leave) window.location.hash = next.slice(1);
    });
  } else {
    window.location.hash = next.slice(1);
  }
}

export function file_detail_missing_message(fileId: number): string {
  return `找不到檔案 #${fileId}，可能已被刪除或尚未匯入`;
}

export function parse_detail_tab(raw: string | null | undefined): FileDetailTab {
  if (raw && is_detail_tab(raw)) return raw;
  return "overview";
}

/** Only allow http(s) links for scrape source hrefs */
export function safe_external_href(url: string | null | undefined): string | null {
  if (!url) return null;
  const trimmed = url.trim();
  if (!/^https?:\/\//i.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return null;
    }
    return parsed.toString();
  } catch {
    return null;
  }
}

/** Same condition and sort, whatever page is showing */
export function library_condition_key(draft: LibraryFilterDraft): string {
  return serialize_library_draft({ ...draft, page: 1, pageSize: 40 });
}
