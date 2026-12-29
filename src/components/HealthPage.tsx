import { useEffect, useState } from "react";
import { getHealthReport } from "../api";
import type { HealthReport } from "../types";
import { navigate_app_route } from "../utils/appRoute";
import { library_query_to_draft } from "../utils/libraryQuery";

const health_texts: Record<string, [label: string, hint: string]> = {
  missingCover: ["缺封面", "開啟後全選，再執行刮削；已有刮削資料的影片請逐部重新刮削"],
  missingDetails: ["缺影片資料", "沒有標題，可批次刮削"],
  missingPreview: ["缺預覽圖", "可批次執行流水線產生"],
  lowQuality: ["畫質偏低", "解析度低於 720p"],
  unreadable: ["無法讀取影音資訊", "檔案可能損壞或格式不支援，請試播確認"],
  missingFile: ["檔案不在磁碟上", "可能已搬走，或外接磁碟未連接"],
  suspectedDuplicate: ["疑似重複", "可到「重複檔」頁並排比較"],
};

export default function HealthPage() {
  const [report, setReport] = useState<HealthReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getHealthReport()
      .then(setReport)
      .catch((err) =>
        setError(err instanceof Error ? err.message : String(err))
      );
  }, []);

  return (
    <div className="space-y-4">
      <h2 className="text-xl font-semibold text-gray-900">健康報告</h2>
      {error && (
        <p role="alert" className="rounded bg-red-50 p-3 text-sm text-red-700">
          {error}
        </p>
      )}
      {!report && !error && <p className="text-gray-500">載入中…</p>}
      {report && (
        <>
          <p className="text-sm text-gray-600">共 {report.total} 部影片</p>
          <ul className="divide-y divide-gray-100 rounded-lg bg-white shadow">
            {report.items.map((item) => {
              const [label, hint] = health_texts[item.key] ?? [item.key, ""];
              return (
                <li key={item.key}>
                  <button
                    type="button"
                    disabled={item.count === 0}
                    onClick={() =>
                      navigate_app_route({
                        kind: "tab",
                        tab: "browser",
                        library: library_query_to_draft(item.query),
                      })
                    }
                    className="flex w-full items-center gap-4 px-4 py-3 text-left enabled:hover:bg-slate-50 disabled:text-gray-400"
                  >
                    <span className="flex-1">
                      <span className="block font-medium">{label}</span>
                      <span className="block text-sm text-gray-500">{hint}</span>
                    </span>
                    <span className="text-lg tabular-nums">{item.count}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}
    </div>
  );
}
