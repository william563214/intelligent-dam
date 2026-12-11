import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata } from "../types";
import { default_library_filter_draft } from "../utils/libraryQuery";
import {
  library_view_mode_storage_key,
} from "../utils/libraryViewMode";
import { flush, h, mount } from "../test/domRender";

const queryLibrary = vi.fn();
const queryLibraryPendingCounts = vi.fn();
const listFilteredFileIds = vi.fn();
const batchEditFilesMetadata = vi.fn();
const listTags = vi.fn(async (): Promise<{ id: number; name: string; category: string }[]> => []);
const listStudios = vi.fn(async (): Promise<string[]> => []);
const getSettings = vi.fn(async () => ({ scanDirectories: [] as string[] }));
const getLastUndoableOrganizeBatch = vi.fn(async () => null);

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

vi.mock("../api", () => ({
  queryLibrary: (arg: unknown) => queryLibrary(arg),
  queryLibraryPendingCounts: (arg: unknown) => queryLibraryPendingCounts(arg),
  listFilteredFileIds: (arg: unknown) => listFilteredFileIds(arg),
  batchEditFilesMetadata: (arg: unknown) => batchEditFilesMetadata(arg),
  listTags: () => listTags(),
  listStudios: () => listStudios(),
  getSettings: () => getSettings(),
  getLastUndoableOrganizeBatch: () => getLastUndoableOrganizeBatch(),
  enqueuePipelineJobs: vi.fn(),
  executeBatchOrganize: vi.fn(),
  organizeEligibleFiles: vi.fn(),
  previewBatchOrganize: vi.fn(),
  undoLastOrganizeBatch: vi.fn(),
}));

vi.mock("../utils/spritePreview", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../utils/spritePreview")>();
  return {
    ...actual,
    path_to_asset_url: async (path: string) => path,
    load_sprite_preview: async () => null,
  };
});

function sample_item(id: number, title: string): FileWithMetadata {
  return {
    file: {
      id,
      path: `C:/videos/${title}.mp4`,
      size: 2048,
      created_at: "2024-01-01",
      phash: null,
      status: "ready",
      duration: 90,
      width: 1280,
      height: 720,
    },
    metadata: {
      file_id: id,
      title,
      studio: null,
      release_date: null,
      summary: null,
      cover_image: `C:/covers/${id}.jpg`,
      sprite_sheet_path: null,
      source_type: null,
    },
    tags: [{ id: 1, name: "Ada", category: "Actor" }],
  };
}

async function settle_browser() {
  await flush();
  await flush();
  await flush();
}

describe("FileBrowser view modes", () => {
  beforeEach(() => {
    localStorage.clear();
    document.body.innerHTML = "";
    queryLibrary.mockReset();
    queryLibraryPendingCounts.mockReset();
    listFilteredFileIds.mockReset();
    batchEditFilesMetadata.mockReset();
    queryLibrary.mockResolvedValue({
      items: [sample_item(1, "Alpha"), sample_item(2, "Beta")],
      total: 2,
      page: 1,
      pageSize: 40,
    });
    queryLibraryPendingCounts.mockResolvedValue({
      all: 0,
      review: 0,
      candidates: 0,
      scrapeFailed: 0,
      suspectedDuplicate: 0,
      pathCollision: 0,
      missing: 0,
    });
    listFilteredFileIds.mockResolvedValue([1, 2, 3]);
    batchEditFilesMetadata.mockResolvedValue({
      affectedFiles: 2,
      tagsChanged: 2,
      actorsChanged: 0,
      studioChanged: 0,
      changeBatchId: 1,
    });
    listTags.mockResolvedValue([
      { id: 1, name: "Hot", category: "Tag" },
      { id: 2, name: "Ada", category: "Actor" },
    ]);
    listStudios.mockResolvedValue(["StudioA"]);
    getSettings.mockResolvedValue({ scanDirectories: [] });
    getLastUndoableOrganizeBatch.mockResolvedValue(null);
  });

  afterEach(() => {
    document.body.innerHTML = "";
    localStorage.clear();
  });

  it("defaults to grid and switches among list and wall without losing selection", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();

    expect(el.querySelector("[data-testid=library-view-grid]")).toBeTruthy();
    expect(
      el.querySelector("[data-testid=library-view-mode-grid]")?.getAttribute(
        "aria-pressed"
      )
    ).toBe("true");

    const first_checkbox = el.querySelector(
      "[data-testid=library-view-grid] input[type=checkbox]"
    ) as HTMLInputElement;
    await act(async () => {
      first_checkbox.click();
    });
    expect(el.textContent).toContain("已選 1／篩選 2");

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=library-view-mode-list]"
        ) as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(el.querySelector("[data-testid=library-view-list]")).toBeTruthy();
    expect(el.querySelector("[data-testid=library-view-grid]")).toBeNull();
    expect(el.textContent).toContain("已選 1／篩選 2");
    expect(localStorage.getItem(library_view_mode_storage_key)).toBe("list");
    expect(
      (
        el.querySelector(
          "[data-testid=video-list-row-select]"
        ) as HTMLInputElement
      ).checked
    ).toBe(true);

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=library-view-mode-wall]"
        ) as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(el.querySelector("[data-testid=library-view-wall]")).toBeTruthy();
    expect(el.textContent).toContain("已選 1／篩選 2");
    expect(localStorage.getItem(library_view_mode_storage_key)).toBe("wall");
    expect(
      Array.from(
        el.querySelectorAll("[data-testid=video-wall-tile-select]")
      ).some((node) => (node as HTMLInputElement).checked)
    ).toBe(true);

    await unmount();
  });

  it("restores persisted view mode from localStorage", async () => {
    localStorage.setItem(library_view_mode_storage_key, "list");
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    expect(el.querySelector("[data-testid=library-view-list]")).toBeTruthy();
    expect(
      el.querySelector("[data-testid=library-view-mode-list]")?.getAttribute(
        "aria-pressed"
      )
    ).toBe("true");
    await unmount();
  });

  it("falls back to grid when localStorage holds an invalid mode", async () => {
    localStorage.setItem(library_view_mode_storage_key, "cards");
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    expect(el.querySelector("[data-testid=library-view-grid]")).toBeTruthy();
    await unmount();
  });

  it("opens detail from list and wall views", async () => {
    const onOpenFile = vi.fn();
    localStorage.setItem(library_view_mode_storage_key, "list");
    const { default: FileBrowser } = await import("./FileBrowser");
    const list_mount = await mount(
      h(FileBrowser, { onOpenFile })
    );
    await settle_browser();
    await act(async () => {
      (
        list_mount.el.querySelector(
          "[data-testid=video-list-row-open]"
        ) as HTMLElement
      ).click();
    });
    expect(onOpenFile).toHaveBeenCalledWith(1);
    await list_mount.unmount();

    onOpenFile.mockClear();
    localStorage.setItem(library_view_mode_storage_key, "wall");
    const wall_mount = await mount(
      h(FileBrowser, { onOpenFile })
    );
    await settle_browser();
    await act(async () => {
      (
        wall_mount.el.querySelector(
          "[data-testid=video-wall-tile-open]"
        ) as HTMLElement
      ).click();
    });
    expect(onOpenFile).toHaveBeenCalledWith(1);
    await wall_mount.unmount();
  });

  it("wires suspected duplicate resolve actions in list and wall without changing view mode", async () => {
    localStorage.setItem(library_view_mode_storage_key, "list");
    const suspected = sample_item(7, "Dup");
    suspected.file.status = "suspected_duplicate";
    suspected.suspectedDuplicate = {
      keeperId: 1,
      keeperPath: "C:/videos/Alpha.mp4",
      distance: 3,
    };
    queryLibrary.mockResolvedValue({
      items: [suspected],
      total: 1,
      page: 1,
      pageSize: 40,
    });

    const { default: FileBrowser } = await import("./FileBrowser");
    const list_mount = await mount(h(FileBrowser));
    await settle_browser();
    expect(
      list_mount.el.querySelector(
        "[data-testid=video-list-row-confirm-duplicate]"
      )
    ).toBeTruthy();
    expect(localStorage.getItem(library_view_mode_storage_key)).toBe("list");
    await list_mount.unmount();

    localStorage.setItem(library_view_mode_storage_key, "wall");
    const wall_mount = await mount(h(FileBrowser));
    await settle_browser();
    expect(
      wall_mount.el.querySelector(
        "[data-testid=video-wall-tile-confirm-duplicate]"
      )
    ).toBeTruthy();
    expect(localStorage.getItem(library_view_mode_storage_key)).toBe("wall");
    await wall_mount.unmount();
  });

  it("keeps filter query when switching view modes", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const calls_before = queryLibrary.mock.calls.length;

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=library-view-mode-wall]"
        ) as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(queryLibrary.mock.calls.length).toBe(calls_before);
    expect(el.querySelector("[data-testid=library-view-wall]")).toBeTruthy();
    await unmount();
  });

  it("disables batch edit until selection and opens dialog with selected ids", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();

    const batch_edit = el.querySelector(
      "[data-testid=library-batch-edit]"
    ) as HTMLButtonElement;
    expect(batch_edit.disabled).toBe(true);

    const first_checkbox = el.querySelector(
      "[data-testid=library-view-grid] input[type=checkbox]"
    ) as HTMLInputElement;
    await act(async () => {
      first_checkbox.click();
    });
    expect(batch_edit.disabled).toBe(false);

    await act(async () => {
      batch_edit.click();
    });
    await flush();
    expect(
      el.querySelector("[data-testid=batch-metadata-edit-dialog]")
    ).toBeTruthy();
    expect(el.textContent).toContain("已選 1 部影片");
    await unmount();
  });

  it("selects all filtered ids across pages", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=library-select-filtered]"
        ) as HTMLButtonElement
      ).click();
    });
    await settle_browser();

    expect(listFilteredFileIds).toHaveBeenCalled();
    expect(el.textContent).toContain("已選 3／篩選 2");
    expect(el.textContent).toContain("已全選目前篩選 3 部");
    await unmount();
  });

  it("shows folder path filter chip and clears it (#100)", async () => {
    const library = default_library_filter_draft();
    library.pathPrefix = "/videos/movies";
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(
      h(FileBrowser, { library, onLibraryChange })
    );
    await settle_browser();
    expect(el.querySelector("[data-testid=library-folder-filter-chip]")).toBeTruthy();
    expect(el.textContent).toContain("/videos/movies");

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=library-folder-filter-clear]"
        ) as HTMLButtonElement
      ).click();
    });
    await settle_browser();
    expect(
      onLibraryChange.mock.calls.some(
        (call) => (call[0] as { pathPrefix?: string }).pathPrefix === ""
      )
    ).toBe(true);
    await unmount();
  });
});
