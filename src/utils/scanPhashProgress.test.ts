import { describe, expect, it } from "vitest";
import {
  format_scan_phash_progress,
  processing_label_with_scan_progress,
} from "./scanPhashProgress";
import type { ScanPhashProgressEvent } from "../types";

const sample: ScanPhashProgressEvent = {
  completed: 3,
  total: 10,
  currentPath: "/media/clips/foo.mp4",
  fileId: 7,
  phase: "batch",
};

describe("scanPhashProgress", () => {
  it("formats settings progress with counts and basename", () => {
    expect(format_scan_phash_progress(sample)).toBe("phash 3/10 · foo.mp4");
    expect(format_scan_phash_progress(null)).toBeNull();
    expect(
      format_scan_phash_progress({ ...sample, total: 0 })
    ).toBeNull();
    expect(
      format_scan_phash_progress({
        ...sample,
        phase: "finished",
        currentPath: null,
      })
    ).toBe("phash 3/10 完成");
    expect(
      format_scan_phash_progress({
        ...sample,
        phase: "failed",
        currentPath: null,
      })
    ).toBe("phash 3/10 失敗");
  });

  it("shows completed/total on processing cards", () => {
    expect(processing_label_with_scan_progress("ready", sample)).toBe("就緒");
    expect(processing_label_with_scan_progress("processing", null)).toBe(
      "處理中"
    );
    expect(processing_label_with_scan_progress("processing", sample)).toBe(
      "處理中 3/10"
    );
  });
});
