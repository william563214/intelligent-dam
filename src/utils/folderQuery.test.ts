import { describe, expect, it } from "vitest";
import type { FolderTreeNode } from "../types";
import {
  collect_folder_paths,
  filter_folder_tree,
  folder_count_label,
  folder_empty_message,
  folder_filters_active,
  folder_node_key,
  folder_node_matches,
  library_draft_from_folder_path,
} from "./folderQuery";

const sample_tree = (): FolderTreeNode[] => [
  {
    path: "/videos",
    name: "videos",
    directCount: 1,
    totalCount: 3,
    children: [
      {
        path: "/videos/movies",
        name: "movies",
        directCount: 1,
        totalCount: 2,
        children: [
          {
            path: "/videos/movies/action",
            name: "action",
            directCount: 1,
            totalCount: 1,
            children: [],
          },
        ],
      },
    ],
  },
  {
    path: "",
    name: "其他",
    directCount: 0,
    totalCount: 1,
    children: [
      {
        path: "/tmp/orphan",
        name: "orphan",
        directCount: 1,
        totalCount: 1,
        children: [],
      },
    ],
    synthetic: true,
  },
];

describe("folderQuery", () => {
  it("filters tree by keyword while keeping ancestors", () => {
    const filtered = filter_folder_tree(sample_tree(), "action");
    expect(filtered).toHaveLength(1);
    expect(filtered[0].name).toBe("videos");
    expect(filtered[0].children[0].children[0].name).toBe("action");
    expect(folder_node_matches(sample_tree()[0], "movies")).toBe(true);
    expect(folder_node_matches(sample_tree()[0], "nope")).toBe(false);
  });

  it("collects expandable paths including synthetic key", () => {
    const keys = collect_folder_paths(sample_tree());
    expect(keys).toContain("/videos");
    expect(keys).toContain("/videos/movies/action");
    expect(keys).toContain("synthetic:其他");
    expect(folder_node_key(sample_tree()[1])).toBe("synthetic:其他");
  });

  it("builds library draft from folder path", () => {
    const draft = library_draft_from_folder_path("/videos/movies", 20);
    expect(draft.pathPrefix).toBe("/videos/movies");
    expect(draft.pageSize).toBe(20);
    expect(draft.page).toBe(1);
  });

  it("empty and count helpers", () => {
    expect(folder_empty_message(2, false)).toBeNull();
    expect(folder_empty_message(0, false)).toContain("尚無");
    expect(folder_empty_message(0, true)).toContain("搜尋");
    expect(folder_filters_active("")).toBe(false);
    expect(folder_filters_active(" a ")).toBe(true);
    expect(folder_count_label(3, 3)).toBe("3");
    expect(folder_count_label(1, 4)).toContain("直屬");
  });
});
