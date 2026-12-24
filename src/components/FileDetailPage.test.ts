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
  rating_clear_label,
  reveal_in_explorer_label,
} from "../utils/fileDetail";
import { flush, h, mount } from "../test/domRender";
import type { FileDetail } from "../types";

const getFileDetail = vi.fn();
const openWithDefaultPlayer = vi.fn();
const revealInExplorer = vi.fn();
const setFileRating = vi.fn();

vi.mock("../api", () => ({
  getFileDetail: (...args: unknown[]) => getFileDetail(...args),
  openWithDefaultPlayer: (...args: unknown[]) => openWithDefaultPlayer(...args),
  revealInExplorer: (...args: unknown[]) => revealInExplorer(...args),
  setFileRating: (...args: unknown[]) => setFileRating(...args),
  getScrapeChoicePending: async () => null,
  listFieldProvenance: async () => [],
  listMetadataMergePending: async () => [],
}));

const sample_detail: FileDetail = {
  file: {
    id: 42,
    path: "C:/videos/sample.mp4",
    size: 4096,
    created_at: "2024-01-01",
    phash: null,
    status: "ready",
    rating: 3,
    play_count: 2,
    last_played_at: "2024-04-01 12:00:00",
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
    setFileRating.mockReset();
  });

  it("builds short links for a file", () => {
    const library = default_library_filter_draft();
    const link = (detailTab: "overview" | "metadata") =>
      format_app_route({ kind: "file", fileId: 12, detailTab, library });
    expect(link("overview")).toBe("#/files/12");
    expect(link("metadata")).toBe("#/files/12?tab=metadata");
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

    expect(el.textContent).toContain("播放次數：2");
    expect(el.textContent).toContain(
      `上次觀看：${new Date(Date.UTC(2024, 3, 1, 12)).toLocaleString()}`
    );
    expect(el.textContent).toContain(rating_clear_label);

    const buttons = Array.from(el.querySelectorAll("button"));
    const openBtn = buttons.find((b) =>
      b.textContent?.includes(open_with_default_player_label)
    );
    const revealBtn = buttons.find((b) =>
      b.textContent?.includes(reveal_in_explorer_label)
    );
    expect(openBtn).toBeTruthy();
    expect(revealBtn).toBeTruthy();

    const after_open: FileDetail = {
      ...sample_detail,
      file: {
        ...sample_detail.file,
        play_count: 3,
        last_played_at: "2024-04-02 08:00:00",
      },
    };
    getFileDetail.mockResolvedValueOnce(after_open);

    await act(async () => {
      openBtn!.click();
      await Promise.resolve();
    });
    await flush();
    await flush();
    expect(openWithDefaultPlayer).toHaveBeenCalledWith(42);
    expect(el.textContent).toContain("播放次數：3");
    expect(el.textContent).toContain(
      `上次觀看：${new Date(Date.UTC(2024, 3, 2, 8)).toLocaleString()}`
    );

    await act(async () => {
      revealBtn!.click();
      await Promise.resolve();
    });
    await flush();
    expect(revealInExplorer).toHaveBeenCalledWith(42);
    await unmount();
  });

  it.each(["open", "rate"])(
    "never shows the previous file after moving on (%s)",
    async (action) => {
      const other: FileDetail = {
        ...sample_detail,
        file: { ...sample_detail.file, id: 43, play_count: 9 },
      };
      getFileDetail.mockImplementation(async (id: number) =>
        id === 43 ? other : sample_detail
      );
      // The player or the database takes a while
      let finish = () => {};
      const slow = () => new Promise<void>((resolve) => (finish = resolve));
      openWithDefaultPlayer.mockImplementation(slow);
      setFileRating.mockImplementation(slow);
      const { default: FileDetailPage } = await import("./FileDetailPage");
      const page = (fileId: number) =>
        h(FileDetailPage, {
          fileId,
          detailTab: "overview",
          library: default_library_filter_draft(),
        });
      const { el, root, unmount } = await mount(page(42));
      await flush();
      expect(el.textContent).toContain("播放次數：2");
      await act(async () => {
        (action === "rate"
          ? (el.querySelector('button[aria-label="4 星"]') as HTMLElement)
          : Array.from(el.querySelectorAll("button")).find((b) =>
              b.textContent?.includes(open_with_default_player_label)
            )!
        ).click();
      });
      await act(async () => root.render(page(43)));
      await flush();
      expect(el.textContent).toContain("播放次數：9");

      await act(async () => finish());
      await flush();
      expect(el.textContent).toContain("播放次數：9");
      await unmount();
    }
  );

  it("keeps unsaved edits while looking at another tab", async () => {
    getFileDetail.mockImplementation(async (id: number) => ({
      ...sample_detail,
      file: { ...sample_detail.file, id },
    }));
    const { default: FileDetailPage } = await import("./FileDetailPage");
    const page = (detailTab: string, fileId = 42) =>
      h(FileDetailPage, {
        fileId,
        detailTab,
        library: default_library_filter_draft(),
      });
    const { el, root, unmount } = await mount(page("metadata"));
    const show = async (tab: string, fileId?: number) => {
      await act(async () => root.render(page(tab, fileId)));
      await flush();
      await flush();
    };
    await flush();
    const title = () => el.querySelector("input[type=text]") as HTMLInputElement;
    await act(async () => {
      Array.from(el.querySelectorAll("button"))
        .find((b) => b.textContent === "編輯")!
        .click();
    });
    await act(async () => {
      Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value"
      )!.set!.call(title(), "Half written");
      title().dispatchEvent(new Event("input", { bubbles: true }));
    });
    await show("overview");
    expect(title().closest("[hidden]")).toBeTruthy();
    await show("metadata");
    expect(title().value).toBe("Half written");
    expect(title().closest("[hidden]")).toBeNull();
    await show("overview", 43);
    expect(title(), "another file starts without an editor").toBeNull();
    await unmount();
  });

  it("sets rating from star buttons (#109)", async () => {
    getFileDetail.mockResolvedValue({
      ...sample_detail,
      file: { ...sample_detail.file, rating: null },
    });
    setFileRating.mockResolvedValue(undefined);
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

    const star4 = el.querySelector(
      'button[aria-label="4 星"]'
    ) as HTMLButtonElement;
    expect(star4).toBeTruthy();
    await act(async () => {
      star4.click();
      await Promise.resolve();
    });
    await flush();
    expect(setFileRating).toHaveBeenCalledWith(42, 4);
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
