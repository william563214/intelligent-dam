import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { takeLinkNotices } from "../api";
import type { LinkNotice } from "../types";
import { notify_library_changed } from "../utils/libraryChanged";

const shown_ms = 8000;

/** Tells on any page what came of browser links and restores, and what watching needs */
export default function LinkNotices() {
  const [notices, setNotices] = useState<LinkNotice[]>([]);

  useEffect(() => {
    let stopped = false;
    let unlisten: (() => void) | undefined;
    const take = async () => {
      try {
        const next = await takeLinkNotices();
        if (stopped || next.length === 0) return;
        const shown_there = document.querySelector("[data-restore-shown]");
        const fresh = next.filter((notice) => !(notice.restore && shown_there));
        setNotices((shown) => [...shown, ...fresh].slice(-3));
        if (next.some((notice) => notice.ok)) notify_library_changed();
      } catch (err) {
        console.error("Failed to read browser link results:", err);
      }
    };
    listen("browser-link", () => void take())
      .then((stop) => {
        if (stopped) return stop();
        unlisten = stop;
        // The link that started the program was handled before this page existed
        return take();
      })
      .catch((err) => console.error("Failed to listen browser-link:", err));
    return () => {
      stopped = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (notices.length === 0) return;
    const timer = setTimeout(() => setNotices([]), shown_ms);
    return () => clearTimeout(timer);
  }, [notices]);

  return (
    <div
      aria-live="polite"
      className="pointer-events-none fixed bottom-4 right-4 z-[60] flex max-w-[calc(100vw-2rem)] flex-col items-end gap-2"
    >
      {notices.map((notice, i) => (
        <p
          key={i}
          className={`rounded-md border px-4 py-2 text-sm shadow-lg ${
            notice.ok
              ? "border-green-200 bg-green-50 text-green-800"
              : "border-red-200 bg-red-50 text-red-700"
          }`}
        >
          {notice.message}
        </p>
      ))}
    </div>
  );
}
