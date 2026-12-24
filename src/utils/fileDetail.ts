import type { FileDetail, FileWithMetadata, Tag } from "../types";
import type { FileDetailTab } from "./appRoute";

export const file_detail_tab_options: {
  value: FileDetailTab;
  label: string;
}[] = [
  { value: "overview", label: "播放與概覽" },
  { value: "file", label: "檔案資訊" },
  { value: "metadata", label: "元資料" },
];

export function display_title(item: FileWithMetadata): string {
  return (
    item.metadata?.title ||
    item.file.path.split(/[/\\]/).pop() ||
    `檔案 #${item.file.id}`
  );
}

export function split_actor_and_tags(tags: Tag[]): {
  actors: Tag[];
  otherTags: Tag[];
} {
  const actors: Tag[] = [];
  const otherTags: Tag[] = [];
  for (const tag of tags) {
    if ((tag.category || "").toLowerCase() === "actor") {
      actors.push(tag);
    } else {
      otherTags.push(tag);
    }
  }
  return { actors, otherTags };
}

export function format_file_size(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(2)} KB`;
  if (bytes < 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function file_detail_as_with_metadata(detail: FileDetail): FileWithMetadata {
  return {
    file: detail.file,
    metadata: detail.metadata,
    tags: detail.tags,
    sourceIds: detail.sourceIds,
    suspectedDuplicate: detail.suspectedDuplicate,
    pathCollision: detail.pathCollision,
    organizedAt: detail.organizedAt,
    metadataMergePending: detail.metadataMergePending,
    scrapeChoicePending: detail.scrapeChoicePending,
  };
}

export function organize_batch_label(
  batchId: number | null | undefined,
  batchAt: string | null | undefined
): string | null {
  if (batchId == null) return null;
  if (batchAt) return `#${batchId}（${local_time(batchAt)}）`;
  return `#${batchId}`;
}

export const builtin_player_placeholder =
  "內建播放器將於後續階段提供；目前顯示封面預覽";

export const open_with_default_player_label = "用預設播放器開啟";
export const reveal_in_explorer_label = "在檔案總管中顯示";
export const open_with_default_player_title =
  "以系統預設程式開啟此影片檔";
export const reveal_in_explorer_title =
  "在檔案總管開啟所在資料夾並選取此檔";

export const rating_clear_label = "清除評分";
export const rating_stars = [1, 2, 3, 4, 5] as const;

export function format_play_count(count: number | null | undefined): string {
  const n = typeof count === "number" && Number.isFinite(count) ? count : 0;
  return String(Math.max(0, Math.trunc(n)));
}

export function format_last_played_at(
  value: string | null | undefined
): string {
  if (!value || !value.trim()) return "尚未觀看";
  return local_time(value);
}

/** The database keeps UTC as `YYYY-MM-DD HH:MM:SS`, without saying so */
export function local_time(value: string): string {
  const time = new Date(`${value.trim().replace(" ", "T")}Z`);
  return Number.isNaN(time.getTime()) ? value.trim() : time.toLocaleString();
}
