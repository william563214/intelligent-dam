import { useEffect, useRef } from "react";
import { ask } from "./ask";

/** Pages with unsaved edits; true while a save that covers them all is running */
const unsaved = new Map<symbol, boolean>();
let asking: Promise<boolean> | null = null;

/** Marks the page as holding edits that leaving it would throw away */
export function useUnsavedChanges(
  active: boolean,
  saving: boolean,
  edits: unknown
): void {
  const key = useRef(Symbol()).current;
  // Edits given up stay given up until the next edit, however often the page redraws
  useEffect(() => {
    if (!active) return;
    unsaved.set(key, saving);
    return () => {
      unsaved.delete(key);
    };
  }, [key, active, saving, edits]);
}

export function has_unsaved_changes(): boolean {
  return unsaved.size > 0;
}

async function ask_to_discard(): Promise<boolean> {
  try {
    return await ask(
      [...unsaved.values()].every(Boolean)
        ? "儲存還沒完成，仍要離開嗎？若儲存失敗，修改會遺失。"
        : "有未儲存的修改，要放棄嗎？"
    );
  } finally {
    asking = null;
  }
}

/** True when nothing would be lost, or the user gives the edits up */
export async function confirm_discard_changes(): Promise<boolean> {
  if (!has_unsaved_changes()) return true;
  asking ??= ask_to_discard();
  if (!(await asking)) return false;
  // The editor is still there until the page changes: do not ask twice
  unsaved.clear();
  return true;
}
