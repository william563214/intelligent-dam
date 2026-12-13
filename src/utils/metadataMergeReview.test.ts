import { describe, expect, it } from "vitest";
import {
  adopt_blocked_message,
  can_adopt_pending,
  confirm_resolve_message,
  display_pending_value,
  field_label,
  group_pending_by_file,
  is_pending_stale_error,
  is_undo_conflict_error,
  pending_badge_label,
  pending_stale_message,
  provenance_for_field,
  rust_pending_stale_message_core,
  rust_undo_conflict_message_core,
  undo_batch_rejected_message,
  type PendingReviewItem,
} from "./metadataMergeReview";

describe("metadataMergeReview", () => {
  it("labels known merge fields in Traditional Chinese", () => {
    expect(field_label("title")).toBe("標題");
    expect(field_label("actors")).toBe("演員");
    expect(field_label("custom")).toBe("custom");
  });

  it("formats pending scalar and collection values", () => {
    expect(display_pending_value(null)).toBe("（空）");
    expect(display_pending_value("")).toBe("（空）");
    expect(display_pending_value("Hello")).toBe("Hello");
    expect(display_pending_value("[]")).toBe("（空集合）");
    expect(display_pending_value('["A","B"]')).toBe("A, B");
  });

  it("blocks adopt for locked non-empty values (B2)", () => {
    expect(can_adopt_pending(true, "Keep")).toBe(false);
    expect(can_adopt_pending(true, '["Tag"]')).toBe(false);
    expect(can_adopt_pending(true, null)).toBe(true);
    expect(can_adopt_pending(true, "")).toBe(true);
    expect(can_adopt_pending(true, "[]")).toBe(true);
    expect(can_adopt_pending(false, "Keep")).toBe(true);
  });

  it("builds confirm and blocked messages", () => {
    expect(confirm_resolve_message("keep", "title")).toContain("標題");
    expect(confirm_resolve_message("adopt", "studio")).toContain("製片");
    expect(adopt_blocked_message("title")).toContain("B2");
  });

  it("detects whole-batch undo conflict errors from Rust messages", () => {
    // Core must stay byte-aligned with database.rs undo_metadata_change_batch
    expect(rust_undo_conflict_message_core).toBe(
      "refuse undo: field 'title' on file 1 changed after batch"
    );
    expect(is_undo_conflict_error(rust_undo_conflict_message_core)).toBe(true);
    expect(
      is_undo_conflict_error(
        `Failed to undo metadata change batch: Invalid parameter name: ${rust_undo_conflict_message_core}`
      )
    ).toBe(true);
    expect(
      is_undo_conflict_error(
        "refuse undo: field 'tags' on file 9 changed after batch"
      )
    ).toBe(true);
    expect(is_undo_conflict_error("no undoable metadata change batch")).toBe(
      false
    );
    expect(undo_batch_rejected_message("detail")).toContain("整批");
    expect(undo_batch_rejected_message("detail")).toContain("detail");
  });

  it("detects pending is stale errors and builds friendly Chinese tip", () => {
    expect(rust_pending_stale_message_core).toBe("pending is stale");
    expect(is_pending_stale_error(rust_pending_stale_message_core)).toBe(true);
    expect(
      is_pending_stale_error(
        `Failed to resolve merge pending: Invalid parameter name: ${rust_pending_stale_message_core}`
      )
    ).toBe(true);
    expect(is_pending_stale_error("refuse adopt: field locked")).toBe(false);
    const tip = pending_stale_message();
    expect(tip).toContain("過期");
    expect(tip).toContain("重新載入");
    expect(tip.toLowerCase()).not.toContain("pending is stale");
  });

  it("groups pending rows by file and shows badge text", () => {
    const items: PendingReviewItem[] = [
      {
        id: 1,
        fileId: 10,
        field: "title",
        proposedSource: "avdc",
        defaultAction: "keep",
        scrapeRoundId: "r1",
        createdAt: "t",
      },
      {
        id: 2,
        fileId: 10,
        field: "studio",
        proposedSource: "avdc",
        defaultAction: "keep",
        scrapeRoundId: "r1",
        createdAt: "t",
      },
      {
        id: 3,
        fileId: 11,
        field: "title",
        proposedSource: "stashdb",
        defaultAction: "keep",
        scrapeRoundId: "r2",
        createdAt: "t",
      },
    ];
    const grouped = group_pending_by_file(items);
    expect(grouped.get(10)?.length).toBe(2);
    expect(grouped.get(11)?.length).toBe(1);
    expect(pending_badge_label(0)).toBe("");
    expect(pending_badge_label(3)).toBe("待複核 3");
  });

  it("looks up provenance by field", () => {
    const rows = [
      {
        fileId: 1,
        field: "title",
        origin: "manual",
        locked: true,
        updatedAt: "t",
      },
    ];
    expect(provenance_for_field(rows, "title")?.locked).toBe(true);
    expect(provenance_for_field(rows, "studio")).toBeUndefined();
  });
});
