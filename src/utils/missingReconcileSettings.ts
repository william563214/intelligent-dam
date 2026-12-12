import type {
  MissingCleanupOptions,
  MissingReconcileReport,
  MissingReconcileSummary,
} from "../types";

export const default_missing_cleanup_options: MissingCleanupOptions = {
  deleteOrphanCache: true,
  deleteRowsWithoutPersonalData: false,
};

export function format_orphan_cache_bytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) {
    return "—";
  }
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function summarize_missing_report(
  report: MissingReconcileReport | null
): MissingReconcileSummary {
  if (!report) {
    return {
      missingWithPersonalDataCount: 0,
      missingWithoutPersonalDataCount: 0,
      orphanCacheCount: 0,
      orphanCacheBytes: 0,
    };
  }
  return report.summary;
}

export function confirm_missing_cleanup_message(
  summary: MissingReconcileSummary,
  options: MissingCleanupOptions
): string {
  const lines = [
    "確定要執行消失檔案清理嗎？",
    "",
    `含個人資料（將標為 missing 並保留）：${summary.missingWithPersonalDataCount} 筆`,
    `無個人資料：${summary.missingWithoutPersonalDataCount} 筆`,
  ];
  if (options.deleteRowsWithoutPersonalData) {
    lines.push(
      `→ 將刪除無個人資料列 ${summary.missingWithoutPersonalDataCount} 筆`
    );
  } else {
    lines.push("→ 無個人資料列僅標為 missing，不會刪除");
  }
  if (options.deleteOrphanCache) {
    lines.push(
      `孤兒快取：刪除 ${summary.orphanCacheCount} 個（約 ${format_orphan_cache_bytes(summary.orphanCacheBytes)}）`
    );
  } else {
    lines.push("孤兒快取：本次不刪除");
  }
  lines.push("", "含個人資料的列絕不會被刪除。");
  return lines.join("\n");
}

export async function handle_confirm_missing_cleanup(
  summary: MissingReconcileSummary,
  options: MissingCleanupOptions,
  confirmFn: (message: string) => boolean = (message) =>
    window.confirm(message)
): Promise<boolean> {
  return confirmFn(confirm_missing_cleanup_message(summary, options));
}
