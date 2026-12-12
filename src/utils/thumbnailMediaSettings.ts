/** Defaults and clamps for thumbnail density + min free disk (#75) */

export type ThumbnailDensity = "low" | "medium" | "high";

export const default_thumbnail_density: ThumbnailDensity = "medium";
export const default_min_free_disk_mb = 500;
export const max_min_free_disk_mb = 1_048_576;

export const thumbnail_density_options: {
  value: ThumbnailDensity;
  label: string;
  description: string;
}[] = [
  { value: "low", label: "低（5×5）", description: "25 幀" },
  { value: "medium", label: "中（10×10）", description: "100 幀" },
  { value: "high", label: "高（10×15）", description: "150 幀" },
];

export function is_thumbnail_density(
  value: unknown
): value is ThumbnailDensity {
  return value === "low" || value === "medium" || value === "high";
}

export function parse_thumbnail_density(
  value: string | null | undefined
): ThumbnailDensity {
  if (typeof value !== "string") {
    return default_thumbnail_density;
  }
  const normalized = value.trim().toLowerCase();
  if (is_thumbnail_density(normalized)) {
    return normalized;
  }
  return default_thumbnail_density;
}

export function thumbnail_density_sprite_grid(
  density: ThumbnailDensity
): { cols: number; rows: number } {
  switch (density) {
    case "low":
      return { cols: 5, rows: 5 };
    case "high":
      return { cols: 10, rows: 15 };
    case "medium":
    default:
      return { cols: 10, rows: 10 };
  }
}

export function thumbnail_density_frame_count(
  density: ThumbnailDensity
): number {
  const grid = thumbnail_density_sprite_grid(density);
  return grid.cols * grid.rows;
}

export function thumbnail_density_vtt_interval_secs(
  density: ThumbnailDensity,
  duration_secs: number
): number {
  const frames = thumbnail_density_frame_count(density);
  if (
    !Number.isFinite(duration_secs) ||
    duration_secs <= 0 ||
    !Number.isFinite(frames) ||
    frames <= 0
  ) {
    return 0;
  }
  return duration_secs / frames;
}

export function clamp_min_free_disk_mb(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return default_min_free_disk_mb;
  }
  const truncated = Math.trunc(value);
  if (truncated < 0) {
    return 0;
  }
  if (truncated > max_min_free_disk_mb) {
    return max_min_free_disk_mb;
  }
  return truncated;
}

/** Parse Settings number input; empty string keeps default (not 0 / disable) */
export function parse_min_free_disk_mb_input(raw: string): number {
  const trimmed = raw.trim();
  if (trimmed === "") {
    return default_min_free_disk_mb;
  }
  return clamp_min_free_disk_mb(Number(trimmed));
}
