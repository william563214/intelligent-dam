import type { BackupFileInfo, BackupSchedule } from "../types";

export const default_backup_retention_count = 10;

export const backup_schedule_options: {
  value: BackupSchedule;
  label: string;
}[] = [
  { value: "off", label: "關閉" },
  { value: "on_startup", label: "啟動時" },
  { value: "daily", label: "每日" },
];

export function clamp_backup_retention_count(value: number): number {
  if (!Number.isFinite(value)) {
    return default_backup_retention_count;
  }
  return Math.max(1, Math.floor(value));
}

export function format_backup_size(bytes: number): string {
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

export function format_backup_modified_at(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) {
    return "—";
  }
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return String(ms);
  }
}

export function confirm_restore_message(fileLabel: string): string {
  const name = fileLabel.trim() || "所選備份檔";
  return [
    `確定要還原資料庫嗎？`,
    ``,
    `來源：${name}`,
    ``,
    `還原前會先自動備份目前資料庫，再以備份檔替換。`,
    `還原期間應用程式會短暫無法存取資料庫。`,
    `等待中的背景工作會被取消，需要時請重新加入。`,
    `有工作執行中時，最多會等它們 10 分鐘才開始還原；這段期間的變更會被備份取代。`,
  ].join("\n");
}

export async function handle_confirm_restore(
  fileLabel: string,
  confirmFn: (message: string) => boolean = (message) =>
    window.confirm(message)
): Promise<boolean> {
  return confirmFn(confirm_restore_message(fileLabel));
}

export function sort_backups_newest_first(
  rows: BackupFileInfo[]
): BackupFileInfo[] {
  return [...rows].sort((a, b) => {
    if (b.modifiedAtMs !== a.modifiedAtMs) {
      return b.modifiedAtMs - a.modifiedAtMs;
    }
    return b.fileName.localeCompare(a.fileName);
  });
}
