import {
  codec_bucket_none,
  codec_bucket_probe_failed,
  codec_bucket_unprobed,
  type CodecCount,
  type CodecDistribution,
  type ScanMediaInfoProgressEvent,
} from "../types";

/** Display label for a codec distribution bucket name (#140 N4) */
export function format_codec_bucket_label(name: string): string {
  switch (name) {
    case codec_bucket_unprobed:
      return "尚未探測";
    case codec_bucket_probe_failed:
      return "探測失敗";
    case codec_bucket_none:
      return "無該流";
    default:
      return name;
  }
}

/** Format one codec count row for Settings */
export function format_codec_count_row(row: CodecCount): string {
  return `${format_codec_bucket_label(row.name)} · ${row.count}`;
}

/** Compact summary line for codec distribution */
export function format_codec_distribution_summary(
  dist: CodecDistribution | null | undefined
): string | null {
  if (!dist) {
    return null;
  }
  const video = dist.videoCodecs
    .slice(0, 4)
    .map(format_codec_count_row)
    .join("、");
  const audio = dist.audioCodecs
    .slice(0, 4)
    .map(format_codec_count_row)
    .join("、");
  if (!video && !audio) {
    return null;
  }
  return `影像：${video || "（無）"}；音訊：${audio || "（無）"}`;
}

/** Format media-info backfill progress for Settings (#140 N5) */
export function format_backfill_media_info_progress(
  progress: ScanMediaInfoProgressEvent | null | undefined
): string | null {
  if (!progress || progress.total <= 0) {
    return null;
  }
  const base = `媒體資訊 ${progress.completed}/${progress.total}`;
  if (progress.phase === "finished") {
    return `${base} · 完成`;
  }
  if (progress.phase === "cancelled") {
    return `${base} · 已取消`;
  }
  if (progress.phase === "failed") {
    return `${base} · 失敗`;
  }
  if (progress.currentPath) {
    const name =
      progress.currentPath.split(/[/\\]/).pop() || progress.currentPath;
    return `${base} · ${name}`;
  }
  return base;
}
