import type { ScanPhashProgressEvent } from "../types";
import { status_label } from "./fileStatus";

/** Format scan phash progress for Settings / file cards */
export function format_scan_phash_progress(
  progress: ScanPhashProgressEvent | null | undefined
): string | null {
  if (!progress || progress.total <= 0) {
    return null;
  }
  const base = `phash ${progress.completed}/${progress.total}`;
  if (progress.phase === "finished") {
    return `${base} 完成`;
  }
  if (progress.phase === "failed") {
    return `${base} 失敗`;
  }
  if (progress.currentPath) {
    const name =
      progress.currentPath.split(/[/\\]/).pop() || progress.currentPath;
    return `${base} · ${name}`;
  }
  return base;
}

/** Status badge text when a card is mid-scan phash */
export function processing_label_with_scan_progress(
  status: string,
  progress: ScanPhashProgressEvent | null | undefined
): string {
  if (status !== "processing") {
    return status_label(status);
  }
  if (!progress || progress.total <= 0) {
    return status_label("processing");
  }
  return `處理中 ${progress.completed}/${progress.total}`;
}
