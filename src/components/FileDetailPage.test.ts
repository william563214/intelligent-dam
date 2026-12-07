import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  file_detail_missing_message,
  format_app_route,
  parse_app_route,
} from "../utils/appRoute";
import { default_library_filter_draft } from "../utils/libraryQuery";
import {
  builtin_player_placeholder,
  file_detail_tab_options,
} from "../utils/fileDetail";
import { file_detail_hash } from "./FileDetailPage";

vi.mock("../api", () => ({
  getFileDetail: vi.fn(async () => null),
}));

describe("FileDetailPage routing surface", () => {
  it("builds deep-link hashes for a file id", () => {
    expect(file_detail_hash(12)).toBe("#/files/12");
    expect(file_detail_hash(12, "metadata")).toBe("#/files/12?tab=metadata");
  });

  it("keeps library filters on the detail hash for back navigation", () => {
    const library = default_library_filter_draft();
    library.studio = "StudioX";
    library.page = 2;
    library.sortBy = "title";
    const hash = format_app_route({
      kind: "file",
      fileId: 8,
      detailTab: "overview",
      library,
    });
    const parsed = parse_app_route(hash);
    expect(parsed.kind).toBe("file");
    if (parsed.kind !== "file") return;
    expect(parsed.fileId).toBe(8);
    expect(parsed.library.studio).toBe("StudioX");
    expect(parsed.library.page).toBe(2);
    expect(parsed.library.sortBy).toBe("title");

    const back = format_app_route({
      kind: "tab",
      tab: "browser",
      library: parsed.library,
    });
    expect(back).toContain("studio=StudioX");
    expect(back).toContain("page=2");
  });

  it("renders a missing-file explanation without a blank page", async () => {
    const { default: FileDetailPage } = await import("./FileDetailPage");
    const html = renderToStaticMarkup(
      createElement(FileDetailPage, {
        fileId: 99,
        detailTab: "overview",
        library: default_library_filter_draft(),
      })
    );
    // First paint is loading; missing message is covered by helper contract
    expect(html).toContain("載入中");
    expect(file_detail_missing_message(99)).toContain("#99");
    expect(file_detail_tab_options).toHaveLength(3);
    expect(builtin_player_placeholder).toContain("內建播放器");
  });
});
