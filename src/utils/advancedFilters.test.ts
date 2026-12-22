import { describe, expect, it } from "vitest";
import {
  library_draft_from_search,
  library_draft_to_search,
} from "./appRoute";
import { library_selection_scope_key } from "./batchEditConfirm";
import {
  default_library_filter_draft,
  draft_to_library_query,
  library_filter_chips,
  library_filters_active,
  library_query_to_draft,
  type LibraryFilterDraft,
} from "./libraryQuery";

const full: LibraryFilterDraft = {
  ...default_library_filter_draft(),
  titleContains: "abc",
  tagIds: [3, 5],
  hasMetadata: "no",
  pendingKind: "review",
  minRating: 4,
  minLongSide: 3200,
  maxLongSide: 9000,
  videoCodec: "hevc",
  minDuration: 600,
  maxDuration: 7200,
  minSize: 1,
  maxSize: 9,
  played: "no",
  notPlayedDays: 30,
  health: "missingCover",
  sortBy: "rating",
  sortDir: "asc",
};

describe("advanced library filters", () => {
  it("round-trips through the saved query", () => {
    expect(library_query_to_draft(draft_to_library_query(full))).toEqual(full);
    const unrated = { ...default_library_filter_draft(), unrated: true };
    expect(library_query_to_draft(draft_to_library_query(unrated))).toEqual(
      unrated
    );
  });

  it("round-trips through the address hash", () => {
    expect(library_draft_from_search(library_draft_to_search(full))).toEqual(
      full
    );
  });

  it("ignores malformed numbers in the hash", () => {
    const draft = library_draft_from_search(
      new URLSearchParams("minRating=abc&minSize=-1&maxSize=")
    );
    expect(library_filters_active(draft)).toBe(false);
  });

  it("lists each condition as a chip, and clearing them all leaves none", () => {
    const base = { ...full, titleContains: "", pendingKind: null };
    const tags = [{ id: 3, name: "海邊" }];
    const chips = library_filter_chips(base, tags);
    expect(chips.map((chip) => chip.label)).toEqual([
      "無 Metadata",
      "海邊",
      "標籤 #5",
      "4 星以上",
      "長邊 3200–9000 px",
      "hevc",
      "沒看過",
      "至少 30 天未看",
      "片長 10–120 分",
      "大小 0–0 GB",
      "缺封面",
    ]);
    let draft: LibraryFilterDraft = base;
    for (let left = chips.length; left > 0; left -= 1) {
      draft = { ...draft, ...library_filter_chips(draft, tags)[0].clear };
    }
    expect(library_filters_active(draft)).toBe(false);
  });

  it("changes the selection scope", () => {
    const base = default_library_filter_draft();
    expect(library_selection_scope_key(base)).not.toBe(
      library_selection_scope_key({ ...base, minRating: 4 })
    );
  });
});
