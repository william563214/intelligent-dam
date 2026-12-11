import type { FolderTreeNode } from "../types";
import {
  default_library_filter_draft,
  type LibraryFilterDraft,
} from "./libraryQuery";

/** Flatten tree into a list of expandable paths */
export function collect_folder_paths(nodes: FolderTreeNode[]): string[] {
  const out: string[] = [];
  const walk = (list: FolderTreeNode[]) => {
    for (const node of list) {
      if (node.path) {
        out.push(node.path);
      } else if (node.synthetic) {
        out.push(synthetic_folder_key(node));
      }
      if (node.children?.length) {
        walk(node.children);
      }
    }
  };
  walk(nodes);
  return out;
}

export function synthetic_folder_key(node: FolderTreeNode): string {
  return `synthetic:${node.name}`;
}

export function folder_node_key(node: FolderTreeNode): string {
  if (node.synthetic && !node.path) {
    return synthetic_folder_key(node);
  }
  return node.path || node.name;
}

/** True when keyword matches this node or any descendant */
export function folder_node_matches(
  node: FolderTreeNode,
  keyword: string
): boolean {
  const needle = keyword.trim().toLowerCase();
  if (!needle) return true;
  if (node.name.toLowerCase().includes(needle)) return true;
  if (node.path.toLowerCase().includes(needle)) return true;
  return (node.children || []).some((child) =>
    folder_node_matches(child, needle)
  );
}

/** Filter tree keeping ancestors of matches */
export function filter_folder_tree(
  nodes: FolderTreeNode[],
  keyword: string
): FolderTreeNode[] {
  const needle = keyword.trim();
  if (!needle) return nodes;
  const out: FolderTreeNode[] = [];
  for (const node of nodes) {
    if (!folder_node_matches(node, needle)) continue;
    const children = filter_folder_tree(node.children || [], needle);
    out.push({ ...node, children });
  }
  return out;
}

export function folder_empty_message(
  totalRoots: number,
  filtersActive: boolean
): string | null {
  if (totalRoots > 0) return null;
  if (filtersActive) {
    return "沒有符合目前搜尋條件的資料夾，可清除關鍵字後重試";
  }
  return "尚無已入庫路徑，請先掃描目錄";
}

export function folder_filters_active(keyword: string): boolean {
  return keyword.trim() !== "";
}

/** Build a library draft that applies a folder path prefix (#100) */
export function library_draft_from_folder_path(
  folderPath: string,
  pageSize?: number
): LibraryFilterDraft {
  const draft = default_library_filter_draft(pageSize);
  draft.pathPrefix = folderPath.trim();
  return draft;
}

export function folder_count_label(
  directCount: number,
  totalCount: number
): string {
  if (directCount === totalCount) {
    return String(totalCount);
  }
  return `${totalCount}（直屬 ${directCount}）`;
}
