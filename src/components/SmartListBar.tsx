import { useCallback, useEffect, useState } from "react";
import {
  createSmartList,
  deleteSmartList,
  listSmartLists,
  updateSmartList,
} from "../api";
import type { SmartList } from "../types";
import { serialize_library_draft } from "../utils/appRoute";
import {
  draft_to_library_query,
  library_filters_active,
  library_query_to_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";

/** Same condition and sort, whatever page is showing */
function condition_key(draft: LibraryFilterDraft): string {
  return serialize_library_draft({ ...draft, page: 1, pageSize: 40 });
}

interface SmartListBarProps {
  filter: LibraryFilterDraft;
  onOpen: (draft: LibraryFilterDraft) => void;
}

export default function SmartListBar({ filter, onOpen }: SmartListBarProps) {
  const [lists, setLists] = useState<SmartList[]>([]);
  const [openedId, setOpenedId] = useState<number | null>(null);
  /** null = closed, "new" = saving, "rename" = renaming the opened list */
  const [editing, setEditing] = useState<"new" | "rename" | null>(null);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      setLists(await listSmartLists());
    } catch (err) {
      console.error("Failed to load smart lists:", err);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const current_key = condition_key(filter);
  const matching = lists.find(
    (list) => condition_key(library_query_to_draft(list.query)) === current_key
  );
  const opened = matching ?? lists.find((list) => list.id === openedId);
  const can_save = library_filters_active(filter);

  const run = async (work: () => Promise<number | null>) => {
    setBusy(true);
    setError(null);
    try {
      setOpenedId(await work());
      setEditing(null);
      await reload();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const submit_name = () =>
    run(async () => {
      if (editing === "rename" && opened) {
        return (await updateSmartList(opened.id, { name })).id;
      }
      return (await createSmartList(name, draft_to_library_query(filter))).id;
    });

  const remove = (list: SmartList) => {
    if (!window.confirm(`刪除片單「${list.name}」？影片不會受影響。`)) return;
    void run(async () => {
      await deleteSmartList(list.id);
      return null;
    });
  };

  const small_button =
    "px-2 py-1 text-xs text-gray-700 underline disabled:opacity-50";

  return (
    <div className="space-y-2" data-testid="smart-list-bar">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm text-gray-600">智慧片單</span>
        {lists.length === 0 && (
          <span className="text-xs text-gray-500">
            設定篩選條件後即可存成片單
          </span>
        )}
        {lists.map((list) => (
          <button
            key={list.id}
            type="button"
            aria-pressed={matching?.id === list.id}
            onClick={() => {
              setOpenedId(list.id);
              setEditing(null);
              onOpen(library_query_to_draft(list.query, filter.pageSize));
            }}
            className={`px-2.5 py-1 text-xs rounded border ${
              matching?.id === list.id
                ? "bg-slate-800 text-white border-slate-800"
                : "bg-white text-gray-700 border-gray-300 hover:bg-gray-50"
            }`}
          >
            {list.name}
            {list.origin === "ai" ? "（AI）" : ""}
          </button>
        ))}
        {!matching && (
          <button
            type="button"
            disabled={!can_save || busy}
            onClick={() => {
              setName("");
              setEditing("new");
            }}
            className={small_button}
          >
            存成片單
          </button>
        )}
        {opened && (
          <>
            {!matching && (
              <button
                type="button"
                disabled={!can_save || busy}
                onClick={() =>
                  void run(
                    async () =>
                      (
                        await updateSmartList(opened.id, {
                          query: draft_to_library_query(filter),
                        })
                      ).id
                  )
                }
                className={small_button}
              >
                更新「{opened.name}」的條件
              </button>
            )}
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setName(opened.name);
                setEditing("rename");
              }}
              className={small_button}
            >
              重新命名
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => remove(opened)}
              className={small_button}
            >
              刪除片單
            </button>
          </>
        )}
      </div>
      {editing && (
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void submit_name();
          }}
        >
          <input
            autoFocus
            value={name}
            aria-label="片單名稱"
            placeholder="片單名稱"
            onChange={(e) => setName(e.target.value)}
            className="rounded border border-gray-300 px-2 py-1 text-sm"
          />
          <button
            type="submit"
            disabled={busy || !name.trim()}
            className="rounded bg-blue-600 px-3 py-1 text-sm text-white disabled:bg-gray-400"
          >
            儲存
          </button>
          <button
            type="button"
            onClick={() => setEditing(null)}
            className={small_button}
          >
            取消
          </button>
        </form>
      )}
      {error && (
        <p role="alert" className="text-sm text-red-600">
          {error}
        </p>
      )}
    </div>
  );
}
