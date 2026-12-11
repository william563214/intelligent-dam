import type {
  CategoryKind,
  CategoryListItem,
  CategoryListQuery,
  CategorySortBy,
  CategorySortDir,
} from "../types";
import {
  default_library_filter_draft,
  type LibraryFilterDraft,
} from "./libraryQuery";

export const category_kind_options: {
  value: CategoryKind;
  label: string;
}[] = [
  { value: "tags", label: "標籤" },
  { value: "studios", label: "廠商" },
  { value: "actors", label: "演員" },
];

export const category_sort_options: {
  value: CategorySortBy;
  label: string;
}[] = [
  { value: "fileCount", label: "作品數" },
  { value: "name", label: "名稱" },
];

export interface CategoryFilterDraft {
  nameContains: string;
  sortBy: CategorySortBy;
  sortDir: CategorySortDir;
}

export function default_category_filter_draft(): CategoryFilterDraft {
  return {
    nameContains: "",
    sortBy: "fileCount",
    sortDir: "desc",
  };
}

export function draft_to_category_query(
  draft: CategoryFilterDraft
): CategoryListQuery {
  return {
    nameContains: draft.nameContains.trim() || null,
    sortBy: draft.sortBy,
    sortDir: draft.sortDir,
  };
}

export function category_page_title(kind: CategoryKind): string {
  switch (kind) {
    case "tags":
      return "標籤";
    case "studios":
      return "廠商";
    case "actors":
      return "演員";
  }
}

export function category_empty_message(
  total: number,
  filtersActive: boolean
): string | null {
  if (total > 0) return null;
  if (filtersActive) {
    return "沒有符合目前搜尋條件的項目，可清除關鍵字後重試";
  }
  return "尚無資料";
}

export function category_filters_active(draft: CategoryFilterDraft): boolean {
  return draft.nameContains.trim() !== "";
}

/** Build a library draft that applies one category selection (#101) */
export function library_draft_from_category_item(
  kind: CategoryKind,
  item: CategoryListItem,
  pageSize?: number
): LibraryFilterDraft {
  const draft = default_library_filter_draft(pageSize);
  if (kind === "studios") {
    draft.studio = item.name;
    return draft;
  }
  if (item.id == null || !Number.isSafeInteger(item.id) || item.id <= 0) {
    return draft;
  }
  draft.tagIds = [Math.trunc(item.id)];
  return draft;
}

export function default_sort_dir_for(sortBy: CategorySortBy): CategorySortDir {
  return sortBy === "name" ? "asc" : "desc";
}
