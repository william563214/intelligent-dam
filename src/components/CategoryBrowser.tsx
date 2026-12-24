import { useCallback, useEffect, useRef, useState } from "react";
import {
  listActorCategories,
  listFollows,
  listStudioCategories,
  listTagCategories,
} from "../api";
import type { CategoryKind, CategoryListItem, Follow } from "../types";
import {
  category_empty_message,
  category_filters_active,
  category_page_title,
  category_sort_options,
  default_category_filter_draft,
  default_sort_dir_for,
  draft_to_category_query,
  library_draft_from_category_item,
  type CategoryFilterDraft,
} from "../utils/categoryQuery";
import {
  default_library_filter_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import { notify_library_changed } from "../utils/libraryChanged";
import { navigate_app_route } from "../utils/appRoute";
import FollowButton from "./FollowButton";
import NameMergePanel from "./NameMergePanel";

interface CategoryBrowserProps {
  kind: CategoryKind;
  library: LibraryFilterDraft;
}

export default function CategoryBrowser({
  kind,
  library,
}: CategoryBrowserProps) {
  const [filter, setFilter] = useState<CategoryFilterDraft>(
    default_category_filter_draft
  );
  const [nameInput, setNameInput] = useState("");
  const [items, setItems] = useState<CategoryListItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const [follows, setFollows] = useState<Follow[]>([]);
  const filter_ref = useRef(filter);
  filter_ref.current = filter;
  const request_id_ref = useRef(0);
  const search_timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const loadItems = useCallback(
    async (draft: CategoryFilterDraft) => {
      const request_id = request_id_ref.current + 1;
      request_id_ref.current = request_id;
      try {
        setLoading(true);
        setError(null);
        const query = draft_to_category_query(draft);
        const next =
          kind === "tags"
            ? await listTagCategories(query)
            : kind === "actors"
              ? await listActorCategories(query)
              : await listStudioCategories(query);
        if (request_id !== request_id_ref.current) {
          return;
        }
        setItems(next);
      } catch (err) {
        if (request_id !== request_id_ref.current) {
          return;
        }
        setError(
          err instanceof Error ? err.message : String(err)
        );
      } finally {
        if (request_id === request_id_ref.current) {
          setLoading(false);
        }
      }
    },
    [kind]
  );

  useEffect(() => {
    setPicked([]);
    void loadItems(filter_ref.current);
    return () => {
      if (search_timer.current) {
        clearTimeout(search_timer.current);
      }
    };
  }, [loadItems]);

  const loadFollows = useCallback(() => {
    listFollows()
      .then(setFollows)
      .catch((err) => console.error("Failed to load follows:", err));
  }, []);

  useEffect(() => {
    if (kind !== "tags") loadFollows();
  }, [kind, loadFollows]);

  const applyFilterPatch = (patch: Partial<CategoryFilterDraft>) => {
    const next: CategoryFilterDraft = {
      ...filter_ref.current,
      ...patch,
    };
    setFilter(next);
    void loadItems(next);
  };

  const onNameInputChange = (value: string) => {
    setNameInput(value);
    if (search_timer.current) {
      clearTimeout(search_timer.current);
    }
    search_timer.current = setTimeout(() => {
      applyFilterPatch({ nameContains: value });
    }, 250);
  };

  const clearSearch = () => {
    setNameInput("");
    applyFilterPatch({ nameContains: "" });
  };

  const openInLibrary = (item: CategoryListItem) => {
    const next = library_draft_from_category_item(
      kind,
      item,
      library.pageSize || default_library_filter_draft().pageSize
    );
    navigate_app_route({
      kind: "tab",
      tab: "browser",
      library: next,
    });
  };

  const filtersActive = category_filters_active(filter);
  const emptyMessage = category_empty_message(items.length, filtersActive);
  const title = category_page_title(kind);

  const merge_kind =
    kind === "actors" ? "actor" : kind === "studios" ? "studio" : null;
  const togglePicked = (name: string) =>
    setPicked((prev) =>
      prev.includes(name) ? prev.filter((n) => n !== name) : [...prev, name]
    );

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold text-gray-900">{title}</h2>
          <p className="text-sm text-gray-500 mt-1">
            瀏覽{title}並點擊套用片庫篩選
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <input
            type="search"
            value={nameInput}
            onChange={(e) => onNameInputChange(e.target.value)}
            placeholder={`搜尋${title}名稱`}
            className="min-w-[12rem] rounded border border-gray-300 px-3 py-1.5 text-sm"
          />
          <select
            value={filter.sortBy}
            onChange={(e) => {
              const sortBy = e.target.value as CategoryFilterDraft["sortBy"];
              applyFilterPatch({
                sortBy,
                sortDir: default_sort_dir_for(sortBy),
              });
            }}
            className="rounded border border-gray-300 px-2 py-1.5 text-sm"
          >
            {category_sort_options.map((opt) => (
              <option key={opt.value} value={opt.value}>
                排序：{opt.label}
              </option>
            ))}
          </select>
          <select
            value={filter.sortDir}
            onChange={(e) =>
              applyFilterPatch({
                sortDir: e.target.value as CategoryFilterDraft["sortDir"],
              })
            }
            className="rounded border border-gray-300 px-2 py-1.5 text-sm"
          >
            <option value="desc">降序</option>
            <option value="asc">升序</option>
          </select>
          <button
            type="button"
            onClick={clearSearch}
            disabled={!filtersActive}
            className="btn"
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

      {merge_kind && (
        <NameMergePanel
          key={merge_kind}
          kind={merge_kind}
          picked={picked}
          onClear={() => setPicked([])}
          onChanged={() => {
            setPicked([]);
            void loadItems(filter_ref.current);
            loadFollows();
          }}
        />
      )}

      {loading ? (
        <div className="text-sm text-gray-500">載入中…</div>
      ) : emptyMessage ? (
        <div className="text-sm text-gray-500 bg-white border border-dashed border-gray-200 rounded px-4 py-8 text-center">
          {emptyMessage}
        </div>
      ) : (
        <div className="bg-white rounded-lg shadow overflow-hidden">
          <table className="min-w-full text-sm">
            <thead className="bg-gray-50 text-left text-gray-600">
              <tr>
                <th className="px-4 py-2 font-medium">名稱</th>
                <th className="px-4 py-2 font-medium w-28 text-right">
                  作品數
                </th>
                {merge_kind && (
                  <th className="w-32 px-4 py-2 text-right font-medium md:w-72">
                    新作
                  </th>
                )}
              </tr>
            </thead>
            <tbody>
              {items.map((item) => {
                const row_key =
                  kind === "studios"
                    ? `studio:${item.name}`
                    : `tag:${item.id ?? item.name}`;
                return (
                  <tr
                    key={row_key}
                    className="border-t border-gray-100 hover:bg-slate-50"
                  >
                    <td className="px-4 py-2">
                      {merge_kind && (
                        <input
                          type="checkbox"
                          className="mr-3 align-middle"
                          aria-label={`選取 ${item.name}`}
                          checked={picked.includes(item.name)}
                          onChange={() => togglePicked(item.name)}
                        />
                      )}
                      <button
                        type="button"
                        onClick={() => openInLibrary(item)}
                        className="text-blue-600 hover:underline text-left"
                      >
                        {item.name}
                      </button>
                      {item.aliases && item.aliases.length > 0 && (
                        <span className="ml-2 text-xs text-gray-500">
                          別名：{item.aliases.join("、")}
                        </span>
                      )}
                    </td>
                    <td className="px-4 py-2 text-right text-gray-700 tabular-nums">
                      <button
                        type="button"
                        onClick={() => openInLibrary(item)}
                        className="hover:underline"
                      >
                        {item.fileCount}
                      </button>
                    </td>
                    {merge_kind && (
                      <td className="px-4 py-2 text-right">
                        <FollowButton
                          kind={merge_kind}
                          name={item.name}
                          follows={follows.filter(
                            (f) =>
                              f.source !== "feed" &&
                              f.kind === merge_kind &&
                              f.name === item.name
                          )}
                          onChanged={() => {
                            loadFollows();
                            notify_library_changed();
                          }}
                        />
                      </td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
