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

/** How the backend begins when the old video of an interrupted overwrite is out of reach */
const old_file_away_prefix = "上次覆蓋中斷";

/** `refusal` names the .idam-bak file; an older one there makes it end in -2 or more */
export function confirm_give_up_message(refusal: string): string {
  return (
    `${refusal}\n\n確定要跳過，不再等它嗎？\n` +
    "舊影片不會自動放回去，之後要自己改回原名。\n" +
    "它是上面這個檔案，或同名但結尾是 -2、-3 等的檔案，改名前先確認內容。"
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
  const run = async () => {
    try {
      const outcome = await resolvePathCollision(fileId, action, confirmed);
      return { ok: true as const, outcome };
    } catch (err) {
      return {
        ok: false as const,
        error: err instanceof Error ? err.message : String(err),
      };
    }
  };
  const result = await run();
  if (
    result.ok ||
    action !== "skip" ||
    !result.error.startsWith(old_file_away_prefix) ||
    !(await confirmFn(confirm_give_up_message(result.error)))
  ) {
    return result;
  }
  confirmed = true;
  return await run();
}
