import { describe, expect, it, vi } from "vitest";
import {
  clamp_backup_retention_count,
  confirm_restore_message,
  format_backup_modified_at,
  format_backup_size,
  handle_confirm_restore,
  sort_backups_newest_first,
} from "./dbBackupSettings";
import type { BackupFileInfo } from "../types";

describe("dbBackupSettings", () => {
  it("clamp_backup_retention_count enforces minimum 1", () => {
    expect(clamp_backup_retention_count(0)).toBe(1);
    expect(clamp_backup_retention_count(-3)).toBe(1);
    expect(clamp_backup_retention_count(10.9)).toBe(10);
    expect(clamp_backup_retention_count(Number.NaN)).toBe(10);
  });

  it("format_backup_size renders human units", () => {
    expect(format_backup_size(500)).toBe("500 B");
    expect(format_backup_size(2048)).toContain("KB");
    expect(format_backup_size(5 * 1024 * 1024)).toContain("MB");
  });

  it("format_backup_modified_at handles invalid", () => {
    expect(format_backup_modified_at(0)).toBe("—");
    expect(format_backup_modified_at(1_700_000_000_000).length).toBeGreaterThan(
      0
    );
  });

  it("confirm_restore_message mentions safety backup", () => {
    const msg = confirm_restore_message("demo.db");
    expect(msg).toContain("demo.db");
    expect(msg).toContain("自動備份");
    expect(msg).toContain("等待中的背景工作會被取消，需要時請重新加入。");
    expect(msg).toContain("最多會等它們 10 分鐘");
    expect(msg).toContain("這段期間的變更會被備份取代");
  });

  it("handle_confirm_restore respects dialog result", async () => {
    const decline = vi.fn(() => false);
    await expect(handle_confirm_restore("a.db", decline)).resolves.toBe(false);
    expect(decline).toHaveBeenCalledOnce();

    const accept = vi.fn(() => true);
    await expect(handle_confirm_restore("a.db", accept)).resolves.toBe(true);
  });

  it("sort_backups_newest_first orders by modifiedAtMs", () => {
    const rows: BackupFileInfo[] = [
      {
        fileName: "old.db",
        path: "/old.db",
        sizeBytes: 1,
        modifiedAtMs: 10,
      },
      {
        fileName: "new.db",
        path: "/new.db",
        sizeBytes: 2,
        modifiedAtMs: 20,
      },
    ];
    expect(sort_backups_newest_first(rows).map((r) => r.fileName)).toEqual([
      "new.db",
      "old.db",
    ]);
  });
});
