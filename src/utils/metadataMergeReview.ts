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

export type ResolveMergeAction = "keep" | "adopt";

export interface PendingReviewItem {
  id: number;
  fileId: number;
  field: string;
  currentValue?: string | null;
  proposedValue?: string | null;
  currentOrigin?: string | null;
  proposedSource: string;
  defaultAction: string;
  scrapeRoundId: string;
  createdAt: string;
}

export interface FieldProvenanceView {
  fileId: number;
  field: string;
  origin: string;
  locked: boolean;
  updatedAt: string;
}

export function field_label(field: string): string {
  switch (field) {
    case "title":
      return "標題";
    case "studio":
      return "工作室";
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
        return parsed.length === 0 ? "（空集合）" : parsed.join(", ");
      }
    } catch {
      // fall through
    }
  }
  return raw;
}

/** B2: adopt must refuse locked + non-empty */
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

export function is_undo_conflict_error(message: string): boolean {
  const lower = message.toLowerCase();
  return (
    lower.includes("refuse undo") ||
    lower.includes("changed after") ||
    message.includes("還原已拒絕")
  );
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
