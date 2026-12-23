import { useCallback, useEffect, useRef, useState } from "react";
import { clearErrorLogs, getErrorLogs } from "../api";
import type { ErrorLogEntry } from "../types";
import { ask } from "../utils/ask";
import { error_log_level_filter_options } from "../utils/uiSettingsDefaults";
import { local_time } from "../utils/fileDetail";

export default function ErrorLogPanel() {
  const [logs, setLogs] = useState<ErrorLogEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [levelFilter, setLevelFilter] = useState<string>("");
  const request_id_ref = useRef(0);

  const loadLogs = useCallback(async (level: string) => {
    const request_id = ++request_id_ref.current;
    try {
      setLoading(true);
      setError(null);
      const data = await getErrorLogs(100, level || null);
      if (request_id !== request_id_ref.current) {
        return;
      }
      setLogs(data);
    } catch (err) {
      if (request_id !== request_id_ref.current) {
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (request_id === request_id_ref.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void loadLogs(levelFilter);
  }, [levelFilter, loadLogs]);

  const handleClear = async () => {
    if (!(await ask("確定清除全部錯誤日誌？"))) {
      return;
    }
    try {
      setBusy(true);
      await clearErrorLogs();
      await loadLogs(levelFilter);
    } catch (err) {
      alert(`清除失敗: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div>
      <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-xl font-semibold text-gray-900">錯誤日誌</h2>
        <div className="flex flex-wrap gap-2 items-center">
          <label className="flex items-center gap-2 text-sm text-gray-700">
            <span>等級</span>
            <select
              value={levelFilter}
              onChange={(e) => setLevelFilter(e.target.value)}
              className="rounded border border-gray-300 px-2 py-1 text-sm"
              aria-label="依等級過濾錯誤日誌"
            >
              {error_log_level_filter_options.map((opt) => (
                <option key={opt.value || "all"} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>
          <button
            type="button"
            onClick={() => void loadLogs(levelFilter)}
            className="btn"
          >
            重新整理
          </button>
          <button
            type="button"
            onClick={() => void handleClear()}
            disabled={busy || logs.length === 0}
            className="btn text-red-700"
          >
            清除全部
          </button>
        </div>
      </div>

      <p className="mb-4 text-sm text-gray-600">
        記錄刮削、FFmpeg 預覽與模板搬運失敗，方便排查。可依等級過濾。
      </p>

      {loading && <p className="text-gray-500">載入中...</p>}
      {error && <p className="text-red-500">錯誤: {error}</p>}

      {!loading && !error && logs.length === 0 && (
        <p className="text-gray-500">尚無錯誤紀錄</p>
      )}

      {!loading && logs.length > 0 && (
        <div className="overflow-x-auto bg-white rounded-lg shadow">
          <table className="min-w-full text-sm">
            <thead className="bg-gray-50 text-left text-gray-600">
              <tr>
                <th className="px-3 py-2 font-medium">時間</th>
                <th className="px-3 py-2 font-medium">等級</th>
                <th className="px-3 py-2 font-medium">類別</th>
                <th className="px-3 py-2 font-medium">檔案</th>
                <th className="px-3 py-2 font-medium">訊息</th>
              </tr>
            </thead>
            <tbody>
              {logs.map((row) => (
                <tr key={row.id} className="border-t align-top">
                  <td className="px-3 py-2 whitespace-nowrap text-gray-500">
                    {local_time(row.createdAt)}
                  </td>
                  <td className="px-3 py-2">
                    <span className="inline-block rounded bg-slate-100 px-2 py-0.5 text-slate-800 uppercase text-xs">
                      {row.level || "error"}
                    </span>
                  </td>
                  <td className="px-3 py-2">
                    <span className="inline-block rounded bg-amber-50 px-2 py-0.5 text-amber-900">
                      {row.category}
                    </span>
                  </td>
                  <td
                    className="px-3 py-2 text-gray-700 max-w-xs truncate"
                    title={row.path || ""}
                  >
                    {row.fileId != null ? `#${row.fileId} ` : ""}
                    {row.path || "—"}
                  </td>
                  <td className="px-3 py-2 text-gray-900">
                    <div className="whitespace-pre-wrap break-words">
                      {row.message}
                    </div>
                    {row.detail && (
                      <div className="mt-1 text-xs text-gray-500 whitespace-pre-wrap">
                        {row.detail}
                      </div>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
