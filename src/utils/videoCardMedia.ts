import { file_status } from "./fileStatus";

/** Format seconds as H:MM:SS or M:SS null when missing or invalid */
export function format_duration_seconds(
  seconds: number | null | undefined
): string | null {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) {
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
  // Prefer vertical resolution for progressive labels fall back to width
  const vertical = h ?? w!;
  if (vertical >= 2160 || (w != null && w >= 3840)) return "4K";
  if (vertical >= 1440) return "1440p";
  if (vertical >= 1080) return "1080p";
  if (vertical >= 720) return "720p";
  if (vertical >= 540) return "540p";
  if (vertical >= 480) return "480p";
  if (vertical >= 360) return "360p";
  return `${vertical}p`;
}

/** Ready files hide the status badge to reduce noise (#131) */
export function should_show_status_badge(status: string): boolean {
  return status !== file_status.ready;
}

/**
 * Bottom-right pending dot for merge review or any non-ready status
 */
export function should_show_pending_marker(
  status: string,
  metadata_merge_pending: boolean
): boolean {
  if (metadata_merge_pending) return true;
  return status !== file_status.ready;
}

export function is_organized(organized_at: string | null | undefined): boolean {
  return !!organized_at && organized_at.trim().length > 0;
}
