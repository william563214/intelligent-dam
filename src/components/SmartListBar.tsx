import { useCallback, useEffect, useState } from "react";
import {
  createSmartList,
  deleteSmartList,
  listSmartLists,
  updateSmartList,
} from "../api";
import type { SmartList } from "../types";
import { library_condition_key } from "../utils/appRoute";
import { ask } from "../utils/ask";
import { notify_library_changed } from "../utils/libraryChanged";
import {
  draft_to_library_query,
  library_filters_active,
  library_query_to_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";

interface SmartListBarProps {
  filter: LibraryFilterDraft;
}

export default function SmartListBar({ filter }: SmartListBarProps) {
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

  const current_key = library_condition_key(filter);
  const matching = lists.find(
    (list) =>
      library_condition_key(library_query_to_draft(list.query)) === current_key
  );
  const matching_id = matching?.id;
  useEffect(() => {
    if (matching_id !== undefined) setOpenedId(matching_id);
  }, [matching_id]);
  const opened = matching ?? lists.find((list) => list.id === openedId);
  const opened_id = opened?.id;
  // The name being typed belongs to the list that was open
  useEffect(() => {
    setEditing((current) => (current === "rename" ? null : current));
  }, [opened_id]);
  const can_save = library_filters_active(filter);

  const run = async (work: () => Promise<number | null>) => {
    setBusy(true);
    setError(null);
    try {
      setOpenedId(await work());
      setEditing(null);
      await reload();
      notify_library_changed();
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

  const remove = async (list: SmartList) => {
    if (!(await ask(`刪除片單「${list.name}」？影片不會受影響。`))) return;
    void run(async () => {
      await deleteSmartList(list.id);
      return null;
    });
  };

  if (!can_save) return null;

  return (
    <div className="space-y-2" data-testid="smart-list-bar">
      <div className="flex flex-wrap items-center gap-2">
        {!matching && (
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              setName("");
              setEditing("new");
            }}
            className="btn-link"
          >
            存成片單
          </button>
        )}
        {opened && (
          <>
            {!matching && (
              <button
                type="button"
                disabled={busy}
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
                className="btn-link"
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
              className="btn-link"
            >
              重新命名
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void remove(opened)}
              className="btn-link"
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
            className="btn-primary"
          >
            儲存
          </button>
          <button
            type="button"
            onClick={() => setEditing(null)}
            className="btn-link"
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
