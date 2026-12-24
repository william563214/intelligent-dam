import { resolvePathCollision } from "../api";
import type { ResolvePathCollisionOutcome } from "../types";
import { ask } from "./ask";

export type path_collision_action = "suffix" | "skip" | "overwrite";

export function confirm_overwrite_message(desiredPath: string): string {
  return (
    `確定要覆蓋既有檔案嗎？\n${desiredPath}\n` +
    "既有檔案會移到資源回收筒；沒有回收筒的磁碟會改名保留在原資料夾。\n" +
    "若該路徑屬於媒體庫中的另一筆紀錄，該紀錄會標為缺失。"
  );
}

export function collision_success_message(
  action: path_collision_action,
  fileId: number,
  newPath?: string,
  keptOldFile?: string | null
): string {
  if (action === "skip") {
    return `已跳過搬運：檔案 #${fileId} 維持原路徑`;
  }
  if (action === "suffix") {
    return `已加後綴搬運：檔案 #${fileId} → ${newPath ?? ""}`;
  }
  return (
    `已覆蓋目的地：檔案 #${fileId} → ${newPath ?? ""}` +
    (keptOldFile
      ? `。舊檔沒有移到資源回收筒，仍保留在 ${keptOldFile}`
      : "。舊檔已移到資源回收筒")
  );
}

export async function handle_resolve_path_collision(
  fileId: number,
  action: path_collision_action,
  desiredPath: string,
  confirmFn: (message: string) => boolean | Promise<boolean> = ask
): Promise<
  | { ok: true; outcome: ResolvePathCollisionOutcome }
  | { ok: false; error: string }
> {
  let confirmed = false;
  if (action === "overwrite") {
    if (!(await confirmFn(confirm_overwrite_message(desiredPath)))) {
      return { ok: false, error: "已取消覆蓋" };
    }
    confirmed = true;
  }
  try {
    const outcome = await resolvePathCollision(fileId, action, confirmed);
    return { ok: true as const, outcome };
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}
