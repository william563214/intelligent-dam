import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getFolderTree } from "../api";
import type { FolderTreeNode } from "../types";
import {
  collect_folder_paths,
  filter_folder_tree,
  folder_count_label,
  folder_empty_message,
  folder_filters_active,
  folder_node_key,
  library_draft_from_folder_path,
} from "../utils/folderQuery";
import {
  default_library_filter_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import { navigate_app_route } from "../utils/appRoute";

interface FolderBrowserProps {
  library: LibraryFilterDraft;
}

interface FolderNodeRowProps {
  node: FolderTreeNode;
  depth: number;
  expanded: Set<string>;
  toggleExpanded: (key: string) => void;
  openFolder: (node: FolderTreeNode) => void;
}

function FolderNodeRow({
  node,
  depth,
  expanded,
  toggleExpanded,
  openFolder,
}: FolderNodeRowProps) {
  const key = folder_node_key(node);
  const hasChildren = (node.children || []).length > 0;
  const isExpanded = expanded.has(key);
  const clickable = Boolean(node.path) && !node.synthetic;

  return (
    <>
      <tr className="border-t border-gray-100 hover:bg-slate-50">
        <td className="px-4 py-2">
          <div
            className="flex items-center gap-1"
            style={{ paddingLeft: `${depth * 1.25}rem` }}
          >
            {hasChildren ? (
              <button
                type="button"
                aria-label={isExpanded ? "收合" : "展開"}
                onClick={() => toggleExpanded(key)}
                className="w-6 h-6 text-sm text-gray-600 rounded hover:bg-gray-100"
              >
                {isExpanded ? "▾" : "▸"}
              </button>
            ) : (
              <span className="w-6 inline-block" />
            )}
            {clickable ? (
              <button
                type="button"
                onClick={() => openFolder(node)}
                className="text-blue-600 hover:underline text-left"
                title={node.path}
              >
                {node.name}
              </button>
            ) : (
              <span className="text-gray-800" title={node.path || undefined}>
                {node.name}
              </span>
            )}
          </div>
        </td>
        <td className="px-4 py-2 text-right text-gray-700 tabular-nums">
          {clickable ? (
            <button
              type="button"
              onClick={() => openFolder(node)}
              className="hover:underline"
              title={`直屬 ${node.directCount}／合計 ${node.totalCount}`}
            >
              {folder_count_label(node.directCount, node.totalCount)}
            </button>
          ) : (
            <span title={`直屬 ${node.directCount}／合計 ${node.totalCount}`}>
              {folder_count_label(node.directCount, node.totalCount)}
            </span>
          )}
        </td>
      </tr>
      {hasChildren && isExpanded
        ? node.children.map((child) => (
            <FolderNodeRow
              key={folder_node_key(child)}
              node={child}
              depth={depth + 1}
              expanded={expanded}
              toggleExpanded={toggleExpanded}
              openFolder={openFolder}
            />
          ))
        : null}
    </>
  );
}

export default function FolderBrowser({ library }: FolderBrowserProps) {
  const [roots, setRoots] = useState<FolderTreeNode[]>([]);
  const [keywordInput, setKeywordInput] = useState("");
  const [keyword, setKeyword] = useState("");
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const request_id_ref = useRef(0);
  const search_timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const loadTree = useCallback(async () => {
    const request_id = request_id_ref.current + 1;
    request_id_ref.current = request_id;
    try {
      setLoading(true);
      setError(null);
      const next = await getFolderTree();
      if (request_id !== request_id_ref.current) {
        return;
      }
      setRoots(next);
      // Default expand top-level roots
      setExpanded(new Set(next.map((node) => folder_node_key(node))));
    } catch (err) {
      if (request_id !== request_id_ref.current) {
        return;
      }
      setRoots([]);
      setExpanded(new Set());
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (request_id === request_id_ref.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void loadTree();
    return () => {
      if (search_timer.current) {
        clearTimeout(search_timer.current);
      }
    };
  }, [loadTree]);

  const filtered = useMemo(
    () => filter_folder_tree(roots, keyword),
    [roots, keyword]
  );

  const onKeywordChange = (value: string) => {
    setKeywordInput(value);
    if (search_timer.current) {
      clearTimeout(search_timer.current);
    }
    search_timer.current = setTimeout(() => {
      setKeyword(value);
    }, 250);
  };

  const clearSearch = () => {
    setKeywordInput("");
    setKeyword("");
  };

  const expandAll = () => {
    setExpanded(new Set(collect_folder_paths(filtered)));
  };

  const collapseAll = () => {
    setExpanded(new Set());
  };

  const toggleExpanded = (key: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const openFolder = (node: FolderTreeNode) => {
    if (!node.path || node.synthetic) {
      return;
    }
    const next = library_draft_from_folder_path(
      node.path,
      library.pageSize || default_library_filter_draft().pageSize
    );
    navigate_app_route({
      kind: "tab",
      tab: "browser",
      library: next,
    });
  };

  const filtersActive = folder_filters_active(keyword);
  const emptyMessage = folder_empty_message(filtered.length, filtersActive);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-gray-900">資料夾</h2>
          <p className="text-sm text-gray-500 mt-1">
            依掃描根瀏覽已入庫路徑並點擊套用片庫篩選
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <input
            type="search"
            value={keywordInput}
            onChange={(e) => onKeywordChange(e.target.value)}
            placeholder="搜尋資料夾名稱或路徑"
            className="min-w-[12rem] rounded border border-gray-300 px-3 py-1.5 text-sm"
          />
          <button
            type="button"
            onClick={expandAll}
            disabled={loading || filtered.length === 0}
            className="px-3 py-1.5 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
          >
            全部展開
          </button>
          <button
            type="button"
            onClick={collapseAll}
            disabled={loading || expanded.size === 0}
            className="px-3 py-1.5 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
          >
            全部收合
          </button>
          <button
            type="button"
            onClick={clearSearch}
            disabled={!filtersActive}
            className="px-3 py-1.5 text-sm bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50"
          >
            清除搜尋
          </button>
        </div>
      </div>

      {error ? (
        <div
          role="alert"
          className="text-sm text-red-600 bg-red-50 border border-red-100 rounded px-3 py-2"
        >
          {error}
        </div>
      ) : null}

      {loading ? (
        <div className="text-sm text-gray-500">載入中…</div>
      ) : error ? null : emptyMessage ? (
        <div className="text-sm text-gray-500 bg-white border border-dashed border-gray-200 rounded px-4 py-8 text-center">
          {emptyMessage}
        </div>
      ) : (
        <div className="bg-white rounded-lg shadow overflow-hidden">
          <table className="min-w-full text-sm">
            <thead className="bg-gray-50 text-left text-gray-600">
              <tr>
                <th className="px-4 py-2 font-medium">資料夾</th>
                <th className="px-4 py-2 font-medium w-40 text-right">
                  影片數
                </th>
              </tr>
            </thead>
            <tbody>
              {filtered.map((node) => (
                <FolderNodeRow
                  key={folder_node_key(node)}
                  node={node}
                  depth={0}
                  expanded={expanded}
                  toggleExpanded={toggleExpanded}
                  openFolder={openFolder}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
