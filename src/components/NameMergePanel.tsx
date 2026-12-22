import { useCallback, useEffect, useState } from "react";
import {
  lastNameMerge,
  mergeNames,
  previewNameMerge,
  undoNameMerge,
} from "../api";
import type { NameKind, NameMerge } from "../types";

interface NameMergePanelProps {
  kind: NameKind;
  picked: string[];
  onClear: () => void;
  onChanged: () => void;
}

export default function NameMergePanel({
  kind,
  picked,
  onClear,
  onChanged,
}: NameMergePanelProps) {
  const [canonical, setCanonical] = useState("");
  const [last, setLast] = useState<NameMerge | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const label = kind === "actor" ? "演員" : "廠商";
  const main = picked.includes(canonical) ? canonical : (picked[0] ?? "");

  const loadLast = useCallback(async () => {
    try {
      setLast(await lastNameMerge(kind));
    } catch (err) {
      console.error("Failed to load last name merge:", err);
    }
  }, [kind]);

  useEffect(() => {
    void loadLast();
  }, [loadLast]);

  const run = async (work: () => Promise<string | null>) => {
    setBusy(true);
    setError(null);
    setMessage(null);
    try {
      const done = await work();
      if (done === null) return;
      setMessage(done);
      await loadLast();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const merge = () =>
    run(async () => {
      const preview = await previewNameMerge(kind, picked, main);
      const ok = window.confirm(
        `將「${preview.mergedNames.join("、")}」合併到「${main}」？\n\n` +
          `會更新 ${preview.affectedFiles} 部影片的${label}名稱，之後刮削到舊名稱也會自動歸入。\n` +
          "不會搬移或改名任何影片檔，合併後可以還原。"
      );
      if (!ok) return null;
      const done = await mergeNames(kind, picked, main);
      return `已合併到「${main}」，更新 ${done.affectedFiles} 部影片`;
    });

  const undo = (target: NameMerge) =>
    run(async () => {
      if (
        !window.confirm(
          `還原「${target.mergedNames.join("、")}」→「${target.canonical}」的合併？`
        )
      ) {
        return null;
      }
      const result = await undoNameMerge(kind, target.id);
      const skipped =
        result.skippedFiles > 0
          ? `；${result.skippedFiles} 部在合併後又改過，保留現狀`
          : "";
      return `已還原 ${result.restoredFiles} 部影片${skipped}`;
    });

  return (
    <div className="space-y-2 rounded-lg bg-white p-3 text-sm shadow">
      <div className="flex flex-wrap items-center gap-2">
        {picked.length < 2 ? (
          <span className="text-gray-500">
            同一{label}有多個名稱時，勾選兩個以上即可合併
          </span>
        ) : (
          <>
            <label className="flex items-center gap-2 text-gray-700">
              已選 {picked.length} 個，主要名稱
              <select
                value={main}
                onChange={(e) => setCanonical(e.target.value)}
                className="max-w-xs rounded border border-gray-300 px-2 py-1"
              >
                {picked.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
            <button
              type="button"
              disabled={busy}
              onClick={() => void merge()}
              className="rounded bg-blue-600 px-3 py-1 text-white disabled:bg-gray-400"
            >
              合併
            </button>
          </>
        )}
        {picked.length > 0 && (
          <button
            type="button"
            disabled={busy}
            onClick={onClear}
            className="px-2 py-1 text-gray-600 underline"
          >
            取消選取
          </button>
        )}
        {last && (
          <button
            type="button"
            disabled={busy}
            onClick={() => void undo(last)}
            className="ml-auto px-2 py-1 text-gray-600 underline"
          >
            還原上次合併（{last.canonical}）
          </button>
        )}
      </div>
      {message && (
        <p role="status" className="text-green-700">
          {message}
        </p>
      )}
      {error && (
        <p role="alert" className="text-red-600">
          {error}
        </p>
      )}
    </div>
  );
}
