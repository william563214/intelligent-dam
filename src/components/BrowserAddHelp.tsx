import { useState } from "react";
import { wanted_bookmarklet } from "../utils/wantedBookmarklet";

export default function BrowserAddHelp() {
  const [message, setMessage] = useState<string | null>(null);
  return (
    <details className="rounded-lg border bg-white p-3 text-sm text-gray-700">
      <summary className="cursor-pointer font-medium">從瀏覽器加入</summary>
      <ol className="mt-2 list-decimal space-y-1 pl-5">
        <li>在瀏覽器新增一個書籤，把網址換成下面這段。</li>
        <li>在網頁上選取番號後按那個書籤；沒有選取文字時會用網頁標題。</li>
        <li>第一次使用時，瀏覽器會詢問是否開啟 Intelligent DAM。</li>
      </ol>
      <pre className="mt-2 whitespace-pre-wrap break-all rounded bg-gray-50 p-3 text-xs">
        {wanted_bookmarklet}
      </pre>
      <div className="mt-2 flex items-center gap-3">
        <button
          type="button"
          className="btn"
          onClick={() =>
            void navigator.clipboard
              .writeText(wanted_bookmarklet)
              .then(() => setMessage("已複製"))
              .catch(() => setMessage("無法複製，請手動選取"))
          }
        >
          複製書籤網址
        </button>
        {message && <span role="status">{message}</span>}
      </div>
      <p className="mt-2 text-xs text-gray-600">
        只會把番號加入想要清單，不會下載任何東西。
      </p>
    </details>
  );
}
