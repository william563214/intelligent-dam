import { describe, expect, it, vi } from "vitest";
import {
  batch_edit_has_active_op,
  confirm_batch_edit_message,
  describe_collection_op,
  describe_studio_op,
  handle_confirm_batch_edit,
  library_selection_scope_key,
  summarize_batch_edit_changes,
} from "./batchEditConfirm";

describe("batchEditConfirm", () => {
  it("describes collection and studio ops", () => {
    expect(describe_collection_op("標籤", { mode: "keep" })).toBeNull();
    expect(
      describe_collection_op("標籤", { mode: "add", names: ["A", "B"] })
    ).toBe("標籤：新增 → A、B");
    expect(
      describe_collection_op("演員", { mode: "replace", names: [] })
    ).toBe("演員：取代 → （清空）");
    expect(describe_studio_op({ mode: "clear" })).toBe("廠商：清除");
    expect(describe_studio_op({ mode: "set", value: "  X  " })).toBe(
      "廠商：設定為「X」"
    );
  });

  it("summarizes active changes and detects empty ops", () => {
    expect(
      batch_edit_has_active_op({
        tags: { mode: "keep" },
        actors: { mode: "keep" },
        studio: { mode: "keep" },
      })
    ).toBe(false);
    const lines = summarize_batch_edit_changes({
      fileIds: [1, 2],
      tags: { mode: "remove", names: ["Old"] },
      studio: { mode: "set", value: "StudioX" },
    });
    expect(lines).toEqual([
      "標籤：移除 → Old",
      "廠商：設定為「StudioX」",
    ]);
  });

  it("builds confirm message and gates on count / changes", async () => {
    const confirmFn = vi.fn(() => true);
    expect(await handle_confirm_batch_edit(0, ["x"], confirmFn)).toBe(false);
    expect(await handle_confirm_batch_edit(2, [], confirmFn)).toBe(false);
    expect(
      await handle_confirm_batch_edit(2, ["標籤：新增 → A"], confirmFn)
    ).toBe(true);
    expect(confirmFn).toHaveBeenCalledWith(
      confirm_batch_edit_message(2, ["標籤：新增 → A"])
    );
  });

  it("builds selection scope ignoring page fields", () => {
    const a = library_selection_scope_key({
      titleContains: "x",
      status: "",
      studio: "S",
      pathPrefix: "",
      hasMetadata: "",
      tagIds: [2, 1],
      pendingKind: null,
    });
    const b = library_selection_scope_key({
      titleContains: "x",
      status: "",
      studio: "S",
      pathPrefix: "",
      hasMetadata: "",
      tagIds: [1, 2],
      pendingKind: null,
    });
    expect(a).toBe(b);
  });
});
