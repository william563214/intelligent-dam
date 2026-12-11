import {
  default_library_view_mode,
  is_library_view_mode,
  type LibraryViewMode,
} from "./libraryViewMode";
import { library_default_page_size } from "./libraryQuery";

export type AppLogLevel = "error" | "warn" | "info" | "debug" | "trace";

export const app_log_levels: readonly AppLogLevel[] = [
  "error",
  "warn",
  "info",
  "debug",
  "trace",
] as const;

export const default_app_log_level: AppLogLevel = "info";

export const min_default_page_size = 10;
export const max_default_page_size = 200;

/** Page size choices shown in Settings and FileBrowser */
export const library_page_size_options: readonly number[] = [
  20, 24, 40, 48, 80, 96, 120,
] as const;

export const error_log_level_filter_options: {
  value: "" | "error" | "warn" | "info";
  label: string;
}[] = [
  { value: "", label: "全部等級" },
  { value: "error", label: "Error" },
  { value: "warn", label: "Warn" },
  { value: "info", label: "Info" },
];

export const library_view_setting_options: {
  value: LibraryViewMode;
  label: string;
}[] = [
  { value: "grid", label: "卡片格狀" },
  { value: "list", label: "列表" },
  { value: "wall", label: "封面牆" },
];

export const app_log_level_options: {
  value: AppLogLevel;
  label: string;
}[] = [
  { value: "error", label: "Error" },
  { value: "warn", label: "Warn" },
  { value: "info", label: "Info" },
  { value: "debug", label: "Debug" },
  { value: "trace", label: "Trace" },
];

export function is_app_log_level(value: unknown): value is AppLogLevel {
  return (
    value === "error" ||
    value === "warn" ||
    value === "info" ||
    value === "debug" ||
    value === "trace"
  );
}

export function parse_app_log_level(
  value: string | null | undefined
): AppLogLevel {
  if (is_app_log_level(value)) {
    return value;
  }
  return default_app_log_level;
}

export function parse_default_library_view(
  value: string | null | undefined
): LibraryViewMode {
  if (is_library_view_mode(value)) {
    return value;
  }
  return default_library_view_mode;
}

/** Clamp settings default page size to 10..=200 with safe fallback */
export function clamp_default_page_size(
  value: unknown,
  fallback = library_default_page_size
): number {
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n)) {
    return fallback;
  }
  const truncated = Math.trunc(n);
  if (truncated < min_default_page_size) {
    return min_default_page_size;
  }
  if (truncated > max_default_page_size) {
    return max_default_page_size;
  }
  return truncated;
}
