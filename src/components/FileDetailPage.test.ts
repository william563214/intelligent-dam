import { act } from "react";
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
  open_with_default_player_label,
  reveal_in_explorer_label,
} from "../utils/fileDetail";
import { file_detail_hash } from "./FileDetailPage";
import { flush, h, mount } from "../test/domRender";
import type { FileDetail } from "../types";

const getFileDetail = vi.fn();
const openWithDefaultPlayer = vi.fn();
const revealInExplorer = vi.fn();

vi.mock("../api", () => ({
  getFileDetail: (...args: unknown[]) => getFileDetail(...args),
  openWithDefaultPlayer: (...args: unknown[]) => openWithDefaultPlayer(...args),
  revealInExplorer: (...args: unknown[]) => revealInExplorer(...args),
}));

const sample_detail: FileDetail = {
  file: {
    id: 42,
    path: "C:/videos/sample.mp4",
    size: 4096,
    created_at: "2024-01-01",
    phash: null,
    status: "ready",
  },
  metadata: {
    file_id: 42,
    title: "Sample Clip",
    studio: null,
    release_date: null,
    summary: null,
    cover_image: null,
    sprite_sheet_path: null,
    source_type: null,
  },
  tags: [],
  sourceIds: [],
  organizedAt: null,
  lastOrganizeBatchId: null,
  lastOrganizeBatchAt: null,
};

describe("FileDetailPage routing surface", () => {
  beforeEach(() => {
    getFileDetail.mockReset();
    openWithDefaultPlayer.mockReset();
    revealInExplorer.mockReset();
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

  it("triggers open and reveal actions from overview buttons (#133)", async () => {
    getFileDetail.mockResolvedValue(sample_detail);
    openWithDefaultPlayer.mockResolvedValue(undefined);
    revealInExplorer.mockResolvedValue(undefined);
    const { default: FileDetailPage } = await import("./FileDetailPage");
    const { el, unmount } = await mount(
      h(FileDetailPage, {
        fileId: 42,
        detailTab: "overview",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    await flush();

    const buttons = Array.from(el.querySelectorAll("button"));
    const openBtn = buttons.find((b) =>
      b.textContent?.includes(open_with_default_player_label)
    );
    const revealBtn = buttons.find((b) =>
      b.textContent?.includes(reveal_in_explorer_label)
    );
    expect(openBtn).toBeTruthy();
    expect(revealBtn).toBeTruthy();

    await act(async () => {
      openBtn!.click();
      await Promise.resolve();
    });
    await flush();
    expect(openWithDefaultPlayer).toHaveBeenCalledWith(42);

    await act(async () => {
      revealBtn!.click();
      await Promise.resolve();
    });
    await flush();
    expect(revealInExplorer).toHaveBeenCalledWith(42);
    await unmount();
  });

  it("shows action error when open fails (#133)", async () => {
    getFileDetail.mockResolvedValue(sample_detail);
    openWithDefaultPlayer.mockRejectedValue(
      new Error("檔案路徑不存在或已失效：C:/gone.mp4")
    );
    const { default: FileDetailPage } = await import("./FileDetailPage");
    const { el, unmount } = await mount(
      h(FileDetailPage, {
        fileId: 42,
        detailTab: "overview",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    await flush();

    const openBtn = Array.from(el.querySelectorAll("button")).find((b) =>
      b.textContent?.includes(open_with_default_player_label)
    );
    await act(async () => {
      openBtn!.click();
      await Promise.resolve();
    });
    await flush();

    const alert = el.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("檔案路徑不存在或已失效");
    await unmount();
  });
});
