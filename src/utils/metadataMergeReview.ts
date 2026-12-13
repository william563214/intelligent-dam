import type {
  FieldProvenance,
  MetadataMergePending,
  MetadataMergeResolveAction,
} from "../types";

/** ADR 0002 / #119 metadata merge review helpers */

export const merge_fields = [
  "title",
  "studio",
  "release_date",
  "summary",
  "cover_image",
  "tags",
  "actors",
] as const;

export type MergeField = (typeof merge_fields)[number];

export type ResolveMergeAction = MetadataMergeResolveAction;

export type PendingReviewItem = MetadataMergePending;

export type FieldProvenanceView = FieldProvenance;

export function field_label(field: string): string {
  switch (field) {
    case "title":
      return "標題";
    case "studio":
      return "製片";
    case "release_date":
      return "發行日期";
    case "summary":
      return "簡介";
    case "cover_image":
      return "封面";
    case "tags":
      return "標籤";
    case "actors":
      return "演員";
    default:
      return field;
  }
}

export function display_pending_value(raw: string | null | undefined): string {
  if (raw == null || raw.trim() === "") {
    return "（空）";
  }
  const trimmed = raw.trim();
  if (trimmed.startsWith("[")) {
    try {
      const parsed = JSON.parse(trimmed) as unknown;
      if (Array.isArray(parsed)) {
        if (parsed.length === 0) {
          return "（空集合）";
        }
        const names = parsed.map((item) => {
          if (typeof item === "string") {
            return item;
          }
          if (
            item &&
            typeof item === "object" &&
            "name" in item &&
            typeof (item as { name: unknown }).name === "string"
          ) {
            return (item as { name: string }).name;
          }
          return String(item);
        });
        return names.join(", ");
      }
    } catch {
      // fall through
    }
  }
  return raw;
}

/**
 * Client-side B2 gate for enabling the adopt button.
 * Locked + non-empty current values cannot be overwritten by adopt;
 * empty / null / [] remain adoptable even when locked (fill-empty).
 * Server re-checks provenance at resolve time.
 */
export function can_adopt_pending(
  locked: boolean | undefined,
  currentValue: string | null | undefined
): boolean {
  if (!locked) {
    return true;
  }
  if (currentValue == null || currentValue.trim() === "") {
    return true;
  }
  if (currentValue.trim() === "[]") {
    return true;
  }
  try {
    const parsed = JSON.parse(currentValue) as unknown;
    if (Array.isArray(parsed) && parsed.length === 0) {
      return true;
    }
  } catch {
    // non-json nonempty scalar
  }
  return false;
}

export function adopt_blocked_message(field: string): string {
  return `無法採用建議：${field_label(field)} 已鎖定且非空（B2）。請先解鎖或改為保留現值。`;
}

export function confirm_resolve_message(
  action: ResolveMergeAction,
  field: string
): string {
  if (action === "keep") {
    return `保留現值並清除「${field_label(field)}」的待複核？`;
  }
  return `採用建議值覆寫「${field_label(field)}」？此操作可經變更批次還原。`;
}

export function undo_batch_rejected_message(detail?: string): string {
  const base =
    "還原已拒絕：批次中有欄位在寫入後被修改，整批不會部分還原。";
  if (detail && detail.trim()) {
    return `${base}\n${detail.trim()}`;
  }
  return base;
}

/**
 * Exact Rust undo refusal core from database.rs undo_metadata_change_batch
 * Format refuse undo field name on file id changed after batch
 * Tauri wraps with Failed to undo metadata change batch Invalid parameter name
 */
export const rust_undo_conflict_message_core =
  "refuse undo: field 'title' on file 1 changed after batch";

/** Match Rust undo refusal refuse undo field on file changed after batch */
export function is_undo_conflict_error(message: string): boolean {
  const lower = message.toLowerCase();
  return (
    lower.includes("refuse undo") ||
    lower.includes("changed after batch") ||
    message.includes("還原已拒絕")
  );
}

/**
 * Exact Rust stale adopt core from database.rs resolve_metadata_merge_pending
 * Tauri wraps with Failed to resolve merge pending Invalid parameter name
 */
export const rust_pending_stale_message_core = "pending is stale";

export function is_pending_stale_error(message: string): boolean {
  return message.toLowerCase().includes(rust_pending_stale_message_core);
}

export function pending_stale_message(): string {
  return "待複核資料已過期（欄位現值已變更），已清除過期項目並重新載入最新狀態，請再確認後操作。";
}

export function pending_badge_label(count: number): string {
  if (count <= 0) {
    return "";
  }
  return `待複核 ${count}`;
}

export function group_pending_by_file(
  items: PendingReviewItem[]
): Map<number, PendingReviewItem[]> {
  const map = new Map<number, PendingReviewItem[]>();
  for (const item of items) {
    const list = map.get(item.fileId) || [];
    list.push(item);
    map.set(item.fileId, list);
  }
  return map;
}

export function provenance_for_field(
  rows: FieldProvenanceView[],
  field: string
): FieldProvenanceView | undefined {
  return rows.find((r) => r.field === field);
}
