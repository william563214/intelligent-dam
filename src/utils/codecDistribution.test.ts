import { describe, expect, it } from "vitest";
import {
  codec_bucket_none,
  codec_bucket_probe_failed,
  codec_bucket_unprobed,
  type CodecDistribution,
} from "../types";
import {
  format_backfill_media_info_progress,
  format_codec_bucket_label,
  format_codec_count_row,
  format_codec_distribution_summary,
} from "./codecDistribution";

describe("codecDistribution helpers", () => {
  it("labels N4 buckets in Traditional Chinese", () => {
    expect(format_codec_bucket_label(codec_bucket_unprobed)).toBe("尚未探測");
    expect(format_codec_bucket_label(codec_bucket_probe_failed)).toBe(
      "探測失敗"
    );
    expect(format_codec_bucket_label(codec_bucket_none)).toBe("無該流");
    expect(format_codec_bucket_label("h264")).toBe("h264");
  });

  it("formats distribution summary with bucket labels", () => {
    const dist: CodecDistribution = {
      videoCodecs: [
        { name: codec_bucket_unprobed, count: 2 },
        { name: "h264", count: 1 },
      ],
      audioCodecs: [{ name: codec_bucket_none, count: 3 }],
      containers: [{ name: "mp4", count: 3 }],
    };
    expect(format_codec_count_row(dist.videoCodecs[0])).toBe("尚未探測 · 2");
    expect(format_codec_distribution_summary(dist)).toContain("尚未探測 · 2");
    expect(format_codec_distribution_summary(dist)).toContain("無該流 · 3");
    expect(format_codec_distribution_summary(null)).toBeNull();
  });

  it("formats backfill progress including cancelled", () => {
    expect(format_backfill_media_info_progress(null)).toBeNull();
    expect(
      format_backfill_media_info_progress({
        completed: 1,
        total: 4,
        currentPath: "/a/b/foo.mp4",
        phase: "batch",
      })
    ).toBe("媒體資訊 1/4 · foo.mp4");
    expect(
      format_backfill_media_info_progress({
        completed: 2,
        total: 4,
        phase: "cancelled",
      })
    ).toBe("媒體資訊 2/4 · 已取消");
  });
});
