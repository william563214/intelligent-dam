import { describe, expect, it, vi, beforeEach } from "vitest";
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
import { flush, h, mount } from "../test/domRender";

const getFileDetail = vi.fn();

vi.mock("../api", () => ({
  getFileDetail: (...args: unknown[]) => getFileDetail(...args),
}));

describe("FileDetailPage routing surface", () => {
  beforeEach(() => {
    getFileDetail.mockReset();
  });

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

  it("shows missing-file explanation after load (S7)", async () => {
    getFileDetail.mockResolvedValue(null);
    const { default: FileDetailPage } = await import("./FileDetailPage");
    const { el, unmount } = await mount(
      h(FileDetailPage, {
        fileId: 99,
        detailTab: "overview",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    await flush();
    expect(el.textContent).toContain(file_detail_missing_message(99));
    expect(file_detail_tab_options).toHaveLength(3);
    expect(builtin_player_placeholder).toContain("內建播放器");
    await unmount();
  });
});
