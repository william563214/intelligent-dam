import { useEffect } from "react";
import { ask } from "./ask";

const unsaved = new Set<symbol>();
let asking: Promise<boolean> | null = null;

/** Marks the page as holding edits that leaving it would throw away */
export function useUnsavedChanges(active: boolean): void {
  useEffect(() => {
    if (!active) return;
    const key = Symbol();
    unsaved.add(key);
    return () => {
      unsaved.delete(key);
    };
  }, [active]);
}

export function has_unsaved_changes(): boolean {
  return unsaved.size > 0;
}

async function ask_to_discard(): Promise<boolean> {
  try {
    return await ask("有未儲存的修改，要放棄嗎？");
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
