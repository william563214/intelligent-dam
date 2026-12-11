import { file_status } from "./fileStatus";

/** Format seconds as H:MM:SS or M:SS null when missing or invalid */
export function format_duration_seconds(
  seconds: number | null | undefined
): string | null {
  if (seconds == null || !Number.isFinite(seconds) || seconds <= 0) {
    return null;
  }
  const total = Math.floor(seconds);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  }
  return `${minutes}:${String(secs).padStart(2, "0")}`;
}

/** Map width/height to a short label such as 720p / 1080p / 4K */
export function resolution_label(
  width: number | null | undefined,
  height: number | null | undefined
): string | null {
  const w =
    width != null && Number.isFinite(width) && width > 0
      ? Math.round(width)
      : null;
  const h =
    height != null && Number.isFinite(height) && height > 0
      ? Math.round(height)
      : null;
  if (w == null && h == null) return null;
  // Short edge keeps portrait clips like 1080x1920 as 1080p
  const short_edge =
    w != null && h != null ? Math.min(w, h) : (h ?? w!);
  if (short_edge >= 2160) return "4K";
  if (short_edge >= 1440) return "1440p";
  if (short_edge >= 1080) return "1080p";
  if (short_edge >= 720) return "720p";
  if (short_edge >= 540) return "540p";
  if (short_edge >= 480) return "480p";
  if (short_edge >= 360) return "360p";
  return `${short_edge}p`;
}

/** Ready files hide the status badge to reduce noise (#131) */
export function should_show_status_badge(status: string): boolean {
  return status !== file_status.ready;
}

/**
 * Bottom-right pending dot for merge review, multi-match pick, or non-ready status
 */
export function should_show_pending_marker(
  status: string,
  metadata_merge_pending: boolean,
  scrape_choice_pending = false
): boolean {
  if (metadata_merge_pending || scrape_choice_pending) return true;
  return status !== file_status.ready;
}

export function is_organized(organized_at: string | null | undefined): boolean {
  return !!organized_at && organized_at.trim().length > 0;
}
