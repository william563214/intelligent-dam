import { useCallback, useEffect, useState } from "react";
import { getAiConnection, listAiTagBatches, undoAiTagBatch } from "../api";
import type { AiConnection, AiTagBatch } from "../types";
import { ask } from "../utils/ask";

interface AiAccessPanelProps {
  enabled: boolean;
  onChange: (enabled: boolean) => void;
}

export default function AiAccessPanel({
  enabled,
  onChange,
}: AiAccessPanelProps) {
  const [connection, setConnection] = useState<AiConnection | null>(null);
  const [batches, setBatches] = useState<AiTagBatch[]>([]);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setBatches(await listAiTagBatches());
      setConnection(await getAiConnection());
    } catch (err) {
      setMessage(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const undo = async (batch: AiTagBatch) => {
    const names = batch.tagNames.join("、");
    if (
      !(await ask(
        `移除 AI 這次加入的標籤「${names}」？\n影響 ${batch.fileCount} 部影片，其他標籤不變。`
      ))
    ) {
      return;
    }
    setBusy(true);
    try {
      const removed = await undoAiTagBatch(batch.id);
      setMessage(`已移除 ${removed} 個 AI 加入的標籤`);
      await load();
    } catch (err) {
      setMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const config =
    connection &&
    JSON.stringify({ mcpServers: { "intelligent-dam": connection } }, null, 2);

  return (
    <div className="space-y-3">
      <h3 className="text-base font-semibold text-gray-900">AI 接口（MCP）</h3>
      <label className="flex items-center gap-2 text-sm text-gray-700">
        <input
          type="checkbox"
          checked={enabled}
          onChange={(e) => onChange(e.target.checked)}
        />
        允許這台電腦上的 AI 助手查詢與協助分類（儲存設定後生效）
      </label>
      <ul className="list-disc pl-5 text-xs text-gray-600">
        <li>
          開啟後，AI 助手查到的檔名、資料夾名稱、標籤與影片資料會交給你所連接的 AI
          服務；若是雲端服務，資料會離開這台電腦。
        </li>
        <li>AI 可以新增標籤（可整批還原）與建立智慧片單。</li>
        <li>標題、廠商與演員只會成為待複核建議，由你決定是否採用。</li>
        <li>AI 不能搬移、改名或刪除檔案，也不能確認重複檔。</li>
      </ul>
      {enabled && config && (
        <div>
          <p className="mb-1 text-sm text-gray-700">
            把以下內容加到 AI 助手的 MCP 設定：
          </p>
          <pre className="overflow-x-auto rounded bg-gray-50 p-3 text-xs">
            {config}
          </pre>
          <button
            type="button"
            onClick={() =>
              void navigator.clipboard
                .writeText(config)
                .then(() => setMessage("已複製連線設定"))
                .catch(() => setMessage("無法複製，請手動選取"))
            }
            className="mt-1 text-sm text-blue-700 underline"
          >
            複製
          </button>
        </div>
      )}
      {message && (
        <p role="status" className="text-sm text-gray-700">
          {message}
        </p>
      )}
      {batches.length > 0 && (
        <div>
          <p className="mb-1 text-sm text-gray-700">AI 加入標籤的紀錄</p>
          <ul className="max-h-60 divide-y divide-gray-100 overflow-y-auto rounded border border-gray-200 text-sm">
            {batches.map((batch) => (
              <li key={batch.id} className="flex items-center gap-3 px-3 py-2">
                <span className="min-w-0 flex-1 break-words">
                  {batch.tagNames.join("、")}
                  <span className="ml-2 text-xs text-gray-500">
                    {batch.fileCount} 部影片・{batch.createdAt} UTC
                  </span>
                </span>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void undo(batch)}
                  className="shrink-0 underline disabled:opacity-50"
                >
                  還原
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}
