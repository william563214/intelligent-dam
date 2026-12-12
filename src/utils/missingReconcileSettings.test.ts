import { describe, expect, it, vi } from "vitest";
import type { MissingReconcileReport } from "../types";
import {
  confirm_missing_cleanup_message,
  default_missing_cleanup_options,
  format_orphan_cache_bytes,
  handle_confirm_missing_cleanup,
  summarize_missing_report,
} from "./missingReconcileSettings";

const sample_report: MissingReconcileReport = {
  missingWithPersonalData: [
    {
      fileId: 1,
      path: "/a.mp4",
      size: 10,
      phash: null,
      status: "ready",
      hasPersonalData: true,
      personalData: {
        rating: true,
        tags: false,
        actors: false,
        studio: false,
        playStats: false,
        lockedFields: false,
        metadata: false,
        organized: false,
      },
    },
  ],
  missingWithoutPersonalData: [
    {
      fileId: 2,
      path: "/b.mp4",
      size: 20,
      phash: null,
      status: "ready",
      hasPersonalData: false,
      personalData: {
        rating: false,
        tags: false,
        actors: false,
        studio: false,
        playStats: false,
        lockedFields: false,
        metadata: false,
        organized: false,
      },
    },
  ],
  orphanCache: [
    { path: "/cache/x.jpg", kind: "cover", sizeBytes: 2048 },
  ],
  summary: {
    missingWithPersonalDataCount: 1,
    missingWithoutPersonalDataCount: 1,
    orphanCacheCount: 1,
    orphanCacheBytes: 2048,
  },
};

describe("missingReconcileSettings", () => {
  it("formats orphan cache bytes", () => {
    expect(format_orphan_cache_bytes(500)).toBe("500 B");
    expect(format_orphan_cache_bytes(2048)).toBe("2.0 KB");
    expect(format_orphan_cache_bytes(2 * 1024 * 1024)).toBe("2.00 MB");
  });

  it("summarizes null report as zeros", () => {
    expect(summarize_missing_report(null)).toEqual({
      missingWithPersonalDataCount: 0,
      missingWithoutPersonalDataCount: 0,
      orphanCacheCount: 0,
      orphanCacheBytes: 0,
    });
    expect(summarize_missing_report(sample_report)).toEqual(
      sample_report.summary
    );
  });

  it("builds confirm message with safe defaults", () => {
    const msg = confirm_missing_cleanup_message(
      sample_report.summary,
      default_missing_cleanup_options
    );
    expect(msg).toContain("含個人資料（將標為 missing 並保留）：1 筆");
    expect(msg).toContain("無個人資料列僅標為 missing，不會刪除");
    expect(msg).toContain("孤兒快取：刪除 1 個");
    expect(msg).toContain("絕不會被刪除");
  });

  it("builds confirm message when deleting empty rows", () => {
    const msg = confirm_missing_cleanup_message(sample_report.summary, {
      deleteOrphanCache: false,
      deleteRowsWithoutPersonalData: true,
    });
    expect(msg).toContain("將刪除無個人資料列 1 筆");
    expect(msg).toContain("孤兒快取：本次不刪除");
  });

  it("handle_confirm_missing_cleanup forwards confirm result", async () => {
    const confirmFn = vi.fn().mockReturnValue(true);
    await expect(
      handle_confirm_missing_cleanup(
        sample_report.summary,
        default_missing_cleanup_options,
        confirmFn
      )
    ).resolves.toBe(true);
    expect(confirmFn).toHaveBeenCalledOnce();
  });
});
