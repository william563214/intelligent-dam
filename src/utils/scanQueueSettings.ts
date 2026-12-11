/** Defaults and clamps for scan / queue settings (#96) */

export const default_queue_concurrency = 2;
export const min_queue_concurrency = 1;
export const max_queue_concurrency = 16;

export const default_queue_max_attempts = 3;
export const min_queue_max_attempts = 1;
export const max_queue_max_attempts = 10;

export function clamp_queue_concurrency(value: number): number {
  if (!Number.isFinite(value)) {
    return default_queue_concurrency;
  }
  return Math.min(
    max_queue_concurrency,
    Math.max(min_queue_concurrency, Math.floor(value))
  );
}

export function clamp_queue_max_attempts(value: number): number {
  if (!Number.isFinite(value)) {
    return default_queue_max_attempts;
  }
  return Math.min(
    max_queue_max_attempts,
    Math.max(min_queue_max_attempts, Math.floor(value))
  );
}

export function normalize_scan_exclude_patterns(raw: string[]): string[] {
  const cleaned = raw
    .map((p) => p.trim())
    .filter((p) => p.length > 0);
  return Array.from(new Set(cleaned)).sort();
}

export function parse_exclude_patterns_text(text: string): string[] {
  return normalize_scan_exclude_patterns(
    text.split(/[\n,]+/).map((p) => p.trim())
  );
}

export function format_exclude_patterns_text(patterns: string[]): string {
  return patterns.join("\n");
}
