import { default_advanced_filters, type AdvancedFilterDraft } from "./libraryQuery";
import type {
  BatchEditFilesMetadataRequest,
  CollectionEditMode,
  CollectionEditOp,
  StudioEditMode,
  StudioEditOp,
} from "../types";

export function collection_mode_label(mode: CollectionEditMode): string {
  switch (mode) {
    case "keep":
      return "不動";
    case "add":
      return "新增";
    case "remove":
      return "移除";
    case "replace":
      return "取代";
    default:
      return mode;
  }
}

export function studio_mode_label(mode: StudioEditMode): string {
  switch (mode) {
    case "keep":
      return "不動";
    case "set":
      return "設定";
    case "clear":
      return "清除";
    default:
      return mode;
  }
}

function format_names(names: string[] | undefined): string {
  const cleaned = (names || []).map((n) => n.trim()).filter(Boolean);
  if (cleaned.length === 0) return "（清空）";
  return cleaned.join("、");
}

export function describe_collection_op(
  label: string,
  op: CollectionEditOp | null | undefined
): string | null {
  if (!op || op.mode === "keep") return null;
  return `${label}：${collection_mode_label(op.mode)} → ${format_names(op.names)}`;
}

export function describe_studio_op(
  op: StudioEditOp | null | undefined
): string | null {
  if (!op || op.mode === "keep") return null;
  if (op.mode === "clear") return "廠商：清除";
  const value = (op.value || "").trim();
  if (!value) return "廠商：清除（空白視為清除）";
  return `廠商：設定為「${value}」`;
}

export function summarize_batch_edit_changes(
  request: BatchEditFilesMetadataRequest
): string[] {
  const lines: string[] = [];
  const tags = describe_collection_op("標籤", request.tags);
  if (tags) lines.push(tags);
  const actors = describe_collection_op("演員", request.actors);
  if (actors) lines.push(actors);
  const studio = describe_studio_op(request.studio);
  if (studio) lines.push(studio);
  return lines;
}

export function batch_edit_has_active_op(
  request: Pick<BatchEditFilesMetadataRequest, "tags" | "actors" | "studio">
): boolean {
  const tags_active = Boolean(request.tags && request.tags.mode !== "keep");
  const actors_active = Boolean(
    request.actors && request.actors.mode !== "keep"
  );
  const studio_active = Boolean(
    request.studio && request.studio.mode !== "keep"
  );
  return tags_active || actors_active || studio_active;
}

export function confirm_batch_edit_message(
  fileCount: number,
  changeLines: string[]
): string {
  const changes =
    changeLines.length > 0 ? changeLines.map((l) => `・${l}`).join("\n") : "・（無變更）";
  return `即將批次編輯 ${fileCount} 部影片：\n${changes}\n\n確認後才會寫入，且會標記為手動欄位（之後刮削不會覆蓋）。`;
}

export async function handle_confirm_batch_edit(
  fileCount: number,
  changeLines: string[],
  confirmFn: (message: string) => boolean = (msg) => window.confirm(msg)
): Promise<boolean> {
  if (fileCount <= 0 || changeLines.length === 0) {
    return false;
  }
  return confirmFn(confirm_batch_edit_message(fileCount, changeLines));
}

/** Filter identity for selection scope ignoring page / pageSize */
export function library_selection_scope_key(draft: {
  titleContains: string;
  status: string;
  studio: string;
  pathPrefix: string;
  hasMetadata: string;
  tagIds: number[];
  pendingKind: string | null;
} & Partial<AdvancedFilterDraft>): string {
  return JSON.stringify({
    titleContains: draft.titleContains,
    status: draft.status,
    studio: draft.studio,
    pathPrefix: draft.pathPrefix,
    hasMetadata: draft.hasMetadata,
    tagIds: [...draft.tagIds].sort((a, b) => a - b),
    pendingKind: draft.pendingKind,
    ...Object.fromEntries(
      Object.entries(default_advanced_filters()).map(([key, fallback]) => [
        key,
        draft[key as keyof AdvancedFilterDraft] ?? fallback,
      ])
    ),
  });
}
