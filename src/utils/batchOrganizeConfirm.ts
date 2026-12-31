import type { OrganizeBatch, OrganizePreviewItem } from "../types";
import { local_time } from "./fileDetail";

export function confirm_batch_organize_message(moveCount: number): string {
  return `確認執行 ${moveCount} 筆模板搬移？完成後可用「還原上一批」復原。`;
}

/** Undo covers only previewed moves, and the newest one may be old: show its date */
export function organize_batch_label(batch: OrganizeBatch): string {
  return `批次 #${batch.id}・${local_time(batch.createdAt)}`;
}

export function confirm_batch_undo_message(
  batch?: OrganizeBatch | null
): string {
  if (batch) {
    return `還原${organize_batch_label(batch)}？\n一鍵整理、整理搬移與監控的搬移不在此批。\n狀態不符的檔案會拒絕並寫入錯誤日誌；被拒絕者可再次重試。`;
  }
  return "還原上一批整理？";
}

export function plans_from_preview_items(
  items: OrganizePreviewItem[]
): { fileId: number; dstPath: string }[] {
  return items
    .filter((i) => i.outcome === "move")
    .map((i) => ({ fileId: i.fileId, dstPath: i.dstPath }));
}

export async function handle_confirm_batch_organize(
  moveCount: number,
  confirmFn: (message: string) => boolean = (msg) => window.confirm(msg)
): Promise<boolean> {
  if (moveCount <= 0) {
    return false;
  }
  return confirmFn(confirm_batch_organize_message(moveCount));
}

export async function handle_confirm_batch_undo(
  batch: OrganizeBatch | null | undefined,
  confirmFn: (message: string) => boolean = (msg) => window.confirm(msg)
): Promise<boolean> {
  return confirmFn(confirm_batch_undo_message(batch));
}
