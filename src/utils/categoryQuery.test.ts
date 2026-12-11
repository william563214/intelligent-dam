import { describe, expect, it } from "vitest";
import {
  category_empty_message,
  category_filters_active,
  category_page_title,
  default_category_filter_draft,
  default_sort_dir_for,
  draft_to_category_query,
  library_draft_from_category_item,
} from "./categoryQuery";

describe("categoryQuery", () => {
  it("builds category query from draft", () => {
    const draft = default_category_filter_draft();
    draft.nameContains = "  cool ";
    draft.sortBy = "name";
    draft.sortDir = "asc";
    expect(draft_to_category_query(draft)).toEqual({
      nameContains: "cool",
      sortBy: "name",
      sortDir: "asc",
    });
  });

  it("maps category item click into library filters", () => {
    expect(
      library_draft_from_category_item("studios", {
        name: "StudioX",
        fileCount: 3,
      }).studio
    ).toBe("StudioX");

    expect(
      library_draft_from_category_item("tags", {
        id: 12,
        name: "Cool",
        fileCount: 2,
      }).tagIds
    ).toEqual([12]);

    expect(
      library_draft_from_category_item("actors", {
        id: 9,
        name: "Ann",
        fileCount: 1,
      }).tagIds
    ).toEqual([9]);
  });

  it("handles empty and title helpers", () => {
    expect(category_page_title("tags")).toBe("標籤");
    expect(category_page_title("studios")).toBe("廠商");
    expect(category_page_title("actors")).toBe("演員");
    expect(category_empty_message(3, false)).toBeNull();
    expect(category_empty_message(0, false)).toBe("尚無資料");
    expect(category_empty_message(0, true)).toContain("搜尋條件");
    expect(category_filters_active(default_category_filter_draft())).toBe(
      false
    );
    expect(default_sort_dir_for("name")).toBe("asc");
    expect(default_sort_dir_for("fileCount")).toBe("desc");
  });
});
