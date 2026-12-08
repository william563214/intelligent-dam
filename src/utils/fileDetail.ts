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
  };
}

export function organize_batch_label(
  batchId: number | null | undefined,
  batchAt: string | null | undefined
): string | null {
  if (batchId == null) return null;
  if (batchAt) return `#${batchId}（${batchAt}）`;
  return `#${batchId}`;
}

/** Placeholder copy for #133 external open actions */
export const external_player_placeholder =
  "用預設播放器開啟（將於 #133 提供）";
export const reveal_in_explorer_placeholder =
  "在檔案總管中顯示（將於 #133 提供）";
export const builtin_player_placeholder =
  "內建播放器將於後續階段提供；目前顯示封面預覽";
