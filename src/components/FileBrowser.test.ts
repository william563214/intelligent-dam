import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata, OrganizeBatch } from "../types";
import { default_library_filter_draft } from "../utils/libraryQuery";
import { library_view_mode_storage_key } from "../utils/libraryViewMode";
import { flush, h, mount } from "../test/domRender";

const queryLibrary = vi.fn();
const queryLibraryPendingCounts = vi.fn();
const listFilteredFileIds = vi.fn();
const batchEditFilesMetadata = vi.fn();
const previewBatchOrganize = vi.fn();
const executeBatchOrganize = vi.fn();
const enqueuePipelineJobs = vi.fn();
const organizeEligibleFiles = vi.fn();
const listTags = vi.fn(
  async (): Promise<{ id: number; name: string; category: string }[]> => []
);
const listStudios = vi.fn(async (): Promise<string[]> => []);
const getSettings = vi.fn(async () => ({ scanDirectories: [] as string[] }));
const getLastUndoableOrganizeBatch = vi.fn(
  async (): Promise<OrganizeBatch | null> => null
);
const undoLastOrganizeBatch = vi.fn();
const getLibraryDataVersion = vi.fn(async () => 1);
const resolveSuspectedDuplicate = vi.fn();
const resolvePathCollision = vi.fn();

type event_handler = (event: { payload: unknown }) => void;
const listen_handlers = new Map<string, event_handler>();
const listen = vi.fn(async (event: string, handler: event_handler) => {
  listen_handlers.set(event, handler);
  return () => {
    listen_handlers.delete(event);
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: (event: string, handler: event_handler) => listen(event, handler),
}));

vi.mock("../api", () => ({
  queryLibrary: (arg: unknown) => queryLibrary(arg),
  queryLibraryPendingCounts: (arg: unknown) => queryLibraryPendingCounts(arg),
  listFilteredFileIds: (arg: unknown) => listFilteredFileIds(arg),
  batchEditFilesMetadata: (arg: unknown) => batchEditFilesMetadata(arg),
  listTags: () => listTags(),
  listStudios: () => listStudios(),
  listSmartLists: async () => [],
  getLibraryDataVersion: () => getLibraryDataVersion(),
  resolveSuspectedDuplicate: (...args: unknown[]) =>
    resolveSuspectedDuplicate(...args),
  resolvePathCollision: (...args: unknown[]) => resolvePathCollision(...args),
  getSettings: () => getSettings(),
  getLastUndoableOrganizeBatch: () => getLastUndoableOrganizeBatch(),
  enqueuePipelineJobs: (...args: unknown[]) => enqueuePipelineJobs(...args),
  executeBatchOrganize: () => executeBatchOrganize(),
  organizeEligibleFiles: () => organizeEligibleFiles(),
  previewBatchOrganize: () => previewBatchOrganize(),
  undoLastOrganizeBatch: (...args: unknown[]) => undoLastOrganizeBatch(...args),
}));

vi.mock("../utils/spritePreview", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("../utils/spritePreview")>();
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

function reset_browser_mocks() {
  localStorage.clear();
  sessionStorage.clear();
  document.body.innerHTML = "";
  listen_handlers.clear();
  listen.mockClear();
  queryLibrary.mockReset();
  queryLibraryPendingCounts.mockReset();
  listFilteredFileIds.mockReset();
  batchEditFilesMetadata.mockReset();
  listTags.mockReset();
  listStudios.mockReset();
  getSettings.mockReset();
  getLastUndoableOrganizeBatch.mockReset();
  undoLastOrganizeBatch.mockReset();
  resolveSuspectedDuplicate.mockReset();
  resolvePathCollision.mockReset();
  getLibraryDataVersion.mockReset().mockResolvedValue(1);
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
}

describe("FileBrowser view modes", () => {
  beforeEach(() => {
    reset_browser_mocks();
  });

  afterEach(() => {
    document.body.innerHTML = "";
    localStorage.clear();
    vi.useRealTimers();
  });

  it("defaults to grid and switches among list and wall without losing selection", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();

    expect(el.querySelector("[data-testid=library-view-grid]")).toBeTruthy();
    expect(
      el
        .querySelector("[data-testid=library-view-mode-grid]")
        ?.getAttribute("aria-pressed")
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
      el
        .querySelector("[data-testid=library-view-mode-list]")
        ?.getAttribute("aria-pressed")
    ).toBe("true");
    await unmount();
  });

  it("shows why the library could not be loaded", async () => {
    queryLibrary.mockRejectedValue("Database lock error");
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    expect(el.textContent).toContain("錯誤: Database lock error");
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
    const list_mount = await mount(h(FileBrowser, { onOpenFile }));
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
    const wall_mount = await mount(h(FileBrowser, { onOpenFile }));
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

  it("says which batch 還原上一批 would undo", async () => {
    getLastUndoableOrganizeBatch.mockResolvedValue({
      id: 5,
      createdAt: "2024-01-02 03:04:05",
      status: "completed",
      note: null,
    });
    const when = new Date(Date.UTC(2024, 0, 2, 3, 4, 5)).toLocaleString();
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => false) as never);
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const find = (text: string) =>
      Array.from(el.querySelectorAll("button")).find((node) =>
        node.textContent?.trim().startsWith(text)
      )!;
    await act(async () => find("整理").click());
    expect(find("還原上一批").textContent).toContain(`批次 #5・${when}`);
    await act(async () => find("還原上一批").click());
    expect(confirm).toHaveBeenCalledWith(expect.stringContaining(when));
    expect(undoLastOrganizeBatch).not.toHaveBeenCalled();
    confirm.mockRestore();
    await unmount();
  });

  it.each([
    ["confirm", "已選 1／篩選 1"],
    ["ignore", "已選 2／篩選 1"],
  ])("%s on a duplicate card leaves the right selection", async (action, text) => {
    localStorage.setItem(library_view_mode_storage_key, "list");
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const dup = sample_item(2, "Dup");
    dup.file.status = "suspected_duplicate";
    dup.suspectedDuplicate = {
      keeperId: 1,
      keeperPath: "C:/videos/Alpha.mp4",
      distance: 3,
    };
    const page = (items: FileWithMetadata[]) => ({
      items,
      total: items.length,
      page: 1,
      pageSize: 40,
    });
    queryLibrary.mockResolvedValue(page([sample_item(1, "Alpha"), dup]));
    resolveSuspectedDuplicate.mockResolvedValue({
      kind: action === "confirm" ? "confirmed" : "ignored",
    });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    await act(async () =>
      el
        .querySelector<HTMLElement>("[data-testid=library-select-page]")!
        .click()
    );
    const cards = el.querySelector("[data-testid=library-view-list]")!;
    let reload: (value: unknown) => void = () => {};
    queryLibrary.mockReturnValue(new Promise((resolve) => (reload = resolve)));
    const label = action === "confirm" ? "確認重複" : "忽略";
    await act(async () =>
      Array.from(el.querySelectorAll("button"))
        .find((node) => node.textContent?.trim() === label)!
        .click()
    );
    await settle_browser();
    expect(resolveSuspectedDuplicate).toHaveBeenCalledWith(2, action);
    const same_cards = () =>
      expect(el.querySelector("[data-testid=library-view-list]")).toBe(cards);
    same_cards();
    expect(el.textContent).not.toContain("載入中");
    await act(async () => reload(page([sample_item(1, "Alpha")])));
    await settle_browser();
    same_cards();
    expect(el.textContent).toContain(text);
    confirm.mockRestore();
    await unmount();
  });

  it("a path collision choice keeps the cards on screen", async () => {
    localStorage.setItem(library_view_mode_storage_key, "list");
    const stuck = sample_item(2, "Stuck");
    stuck.file.status = "path_collision";
    stuck.pathCollision = { desiredPath: "C:/sorted/Stuck.mp4" } as never;
    queryLibrary.mockResolvedValue({
      items: [stuck],
      total: 1,
      page: 1,
      pageSize: 40,
    });
    resolvePathCollision.mockResolvedValue({ kind: "skip" });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const list = () => el.querySelector("[data-testid=library-view-list]");
    const before = list()!;
    const loads = queryLibrary.mock.calls.length;
    queryLibrary.mockReturnValue(new Promise(() => {}));
    await act(async () =>
      el
        .querySelector<HTMLElement>(
          "[data-testid=video-list-row-collision-skip]"
        )!
        .click()
    );
    await settle_browser();
    expect(queryLibrary).toHaveBeenCalledTimes(loads + 1);
    expect(list()).toBe(before);
    expect(el.textContent).not.toContain("載入中");
    await unmount();
  });

  it.each([
    ["keeps the cards when they are current", false],
    ["says so when the asked-for list never came", true],
  ])("a failed background refresh %s", async (_, filter_waiting) => {
    vi.useFakeTimers();
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const grid = () => el.querySelector("[data-testid=library-view-grid]");
    const before = grid();
    const tick = async () => {
      await act(async () => {
        vi.advanceTimersByTime(5000);
      });
      await settle_browser();
    };
    await tick();
    if (filter_waiting) {
      queryLibrary.mockReturnValue(new Promise(() => {}));
      await act(async () =>
        el.querySelector<HTMLElement>('button[aria-label^="降序"]')!.click()
      );
    }
    queryLibrary.mockRejectedValue("database is locked");
    getLibraryDataVersion.mockResolvedValue(2);
    await tick();
    if (filter_waiting) {
      expect(el.textContent).toContain("錯誤: database is locked");
    } else {
      expect(grid()).toBe(before);
      expect(el.textContent).not.toContain("database is locked");
      expect(log).toHaveBeenCalled();
    }
    log.mockRestore();
    await unmount();
  });

  it.each([1, 4, 6])("shows a library restored %i s after it opened", async (seconds) => {
    vi.useFakeTimers();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    const pass = (ms: number) =>
      act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
    await pass(seconds * 1000);
    expect(el.textContent).toContain("Alpha");
    queryLibrary.mockResolvedValue({
      items: [sample_item(9, "Restored")],
      total: 1,
      page: 1,
      pageSize: 40,
    });
    getLibraryDataVersion.mockResolvedValue(2 ** 32 + 1);
    await pass(5100);
    expect(el.textContent).toContain("Restored");
    expect(el.textContent).not.toContain("Alpha");
    await unmount();
  });

  it.each([
    ["confirm-duplicate", "已確認重複"],
    ["ignore-duplicate", "已忽略疑似重複"],
    ["collision-skip", "已跳過搬運"],
  ])("%s says when the list could not be refreshed", async (id, done) => {
    localStorage.setItem(library_view_mode_storage_key, "list");
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const item = sample_item(2, "Two");
    if (id === "collision-skip") {
      item.file.status = "path_collision";
      item.pathCollision = { desiredPath: "C:/sorted/Two.mp4" } as never;
    } else {
      item.file.status = "suspected_duplicate";
      item.suspectedDuplicate = {
        keeperId: 1,
        keeperPath: "C:/videos/Alpha.mp4",
        distance: 3,
      };
    }
    const page = { items: [item], total: 1, page: 1, pageSize: 40 };
    queryLibrary.mockResolvedValue(page);
    resolvePathCollision.mockResolvedValue({ kind: "skip" });
    resolveSuspectedDuplicate.mockResolvedValue({ kind: "ignored" });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const press = async () => {
      await act(async () =>
        el
          .querySelector<HTMLElement>(`[data-testid=video-list-row-${id}]`)!
          .click()
      );
      await settle_browser();
    };
    await press();
    expect(el.textContent).toContain(done);
    expect(el.textContent).not.toContain("清單更新失敗");
    queryLibrary.mockRejectedValue("database is locked");
    await press();
    expect(el.textContent).toContain(done);
    expect(el.textContent).toContain("但清單更新失敗，請按重新整理");
    expect(el.querySelector("[data-testid=library-view-list]")).toBeTruthy();
    log.mockRestore();
    confirm.mockRestore();
    await unmount();
  });

  it.each([true, false])(
    "a refresh that fails during a scan, new sort waiting: %s",
    async (waiting) => {
      vi.useFakeTimers();
      const log = vi.spyOn(console, "error").mockImplementation(() => {});
      const { default: FileBrowser } = await import("./FileBrowser");
      const { el, unmount } = await mount(h(FileBrowser));
      await settle_browser();
      if (waiting) {
        queryLibrary.mockReturnValue(new Promise(() => {}));
        await act(async () =>
          el.querySelector<HTMLElement>('button[aria-label^="降序"]')!.click()
        );
      }
      queryLibrary.mockRejectedValue("database is locked");
      await act(async () => {
        listen_handlers.get("scan-cover-progress")!({
          payload: { phase: "finished" },
        });
        vi.advanceTimersByTime(300);
      });
      await settle_browser();
      const grid = el.querySelector("[data-testid=library-view-grid]");
      expect(grid === null, "old cards gone").toBe(waiting);
      expect(el.textContent!.includes("錯誤: database is locked")).toBe(waiting);
      expect(el.textContent).not.toContain("載入中");
      log.mockRestore();
      await unmount();
    }
  );

  it("explains a batch edit refused over a video that is gone", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    batchEditFilesMetadata.mockRejectedValue("file_id=2 not found");
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const click = async (id: string) => {
      await act(async () =>
        el.querySelector<HTMLElement>(`[data-testid=${id}]`)!.click()
      );
      await settle_browser();
    };
    await click("library-select-page");
    await click("library-batch-edit");
    await click("batch-edit-studio-mode-clear");
    await click("batch-edit-next");
    await click("batch-edit-submit");
    const dialog = el.querySelector(
      "[data-testid=batch-metadata-edit-dialog]"
    )!;
    expect(dialog.textContent).toContain("選取中有影片已不在片庫");
    expect(el.textContent).not.toContain("file_id=");
    expect(el.textContent).toContain("已選 2／篩選 2");
    confirm.mockRestore();
    await unmount();
  });

  it("a change made elsewhere refreshes the cards without removing them", async () => {
    vi.useFakeTimers();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const grid = () => el.querySelector("[data-testid=library-view-grid]");
    const before = grid()!;
    const tick = async () => {
      await act(async () => {
        vi.advanceTimersByTime(5000);
      });
      await settle_browser();
    };
    await tick();
    let answer: (value: unknown) => void = () => {};
    queryLibrary.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    getLibraryDataVersion.mockResolvedValue(2);
    await tick();
    expect(grid(), "while loading").toBe(before);
    expect(el.textContent).not.toContain("載入中");
    await act(async () =>
      answer({
        items: [sample_item(1, "Renamed")],
        total: 1,
        page: 1,
        pageSize: 40,
      })
    );
    expect(grid()).toBe(before);
    expect(el.textContent).toContain("Renamed");
    await unmount();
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

  it("organizes nothing until the user says yes", async () => {
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    enqueuePipelineJobs.mockResolvedValue({ enqueued: 1, skipped: 0, notQueued: [] });
    organizeEligibleFiles.mockResolvedValue({ enqueued: 2, skipped: 0, notQueued: [] });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const click = async (text: string) => {
      await act(async () =>
        Array.from(el.querySelectorAll("button"))
          .find((node) => node.textContent?.trim().startsWith(text))!
          .click()
      );
      await settle_browser();
    };
    await act(async () =>
      el
        .querySelector<HTMLInputElement>(
          "[data-testid=library-view-grid] input[type=checkbox]"
        )!
        .click()
    );
    for (answer of [false, true]) {
      await click("整理搬移");
      expect(enqueuePipelineJobs).toHaveBeenCalledTimes(answer ? 1 : 0);
      await click("整理");
      await click("一鍵整理");
      expect(organizeEligibleFiles).toHaveBeenCalledTimes(answer ? 1 : 0);
    }
    expect(confirm).toHaveBeenCalledTimes(4);
    for (const [message] of confirm.mock.calls) {
      expect(message).toContain("無法一鍵還原");
    }
    confirm.mockRestore();
    await unmount();
  });

  it("keeps what did not fit in the queue selected and says so", async () => {
    vi.spyOn(window, "confirm").mockResolvedValue(true as never);
    enqueuePipelineJobs.mockReset().mockResolvedValue({
      enqueued: 1,
      skipped: 0,
      notQueued: [2],
    });
    organizeEligibleFiles.mockResolvedValue({
      enqueued: 500,
      skipped: 3,
      notQueued: [7, 8],
      notice: "沒有可用的刮削來源",
    });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const boxes = () =>
      Array.from(
        el.querySelectorAll<HTMLInputElement>(
          "[data-testid=library-view-grid] input[type=checkbox]"
        )
      );
    const click = async (text: string) => {
      await act(async () =>
        Array.from(el.querySelectorAll("button"))
          .find((node) => node.textContent?.trim().startsWith(text))!
          .click()
      );
      await settle_browser();
    };
    for (const box of boxes()) await act(async () => box.click());
    await click("產生預覽");
    expect(el.textContent).toContain(
      "已排入 1 個任務（略過 0）。還有 1 部未排入"
    );
    expect(boxes().map((box) => box.checked)).toEqual([false, true]);
    await click("整理");
    await click("一鍵整理");
    expect(el.textContent).toContain(
      "已排入 500 個任務（略過 3）。還有 2 部未排入，請再執行一次。沒有可用的刮削來源"
    );
    vi.restoreAllMocks();
    await unmount();
  });

  it("shows batch actions only with a selection and opens dialog with selected ids", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();

    const find_batch_edit = () =>
      el.querySelector("[data-testid=library-batch-edit]") as HTMLButtonElement;
    expect(find_batch_edit()).toBeNull();

    const first_checkbox = el.querySelector(
      "[data-testid=library-view-grid] input[type=checkbox]"
    ) as HTMLInputElement;
    await act(async () => {
      first_checkbox.click();
    });
    expect(find_batch_edit()).toBeTruthy();

    await act(async () => {
      find_batch_edit().click();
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

  it("drops a select-all answer that arrives after the filter changed", async () => {
    let answer = (_ids: number[]) => {};
    listFilteredFileIds.mockReturnValue(
      new Promise<number[]>((resolve) => {
        answer = resolve;
      })
    );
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

    const status_select = Array.from(el.querySelectorAll("select")).find(
      (node) => Array.from(node.options).some((opt) => opt.value === "ready")
    )!;
    await act(async () => {
      status_select.value = "ready";
      status_select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle_browser();
    await act(async () => {
      answer([1, 2, 3]);
    });
    await settle_browser();

    expect(el.textContent).not.toContain("已選 3");
    expect(el.textContent).toContain("篩選已變更");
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
    expect(
      el.querySelector("[data-testid=library-folder-filter-chip]")
    ).toBeTruthy();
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

describe("FileBrowser library query follow-up (#136)", () => {
  beforeEach(() => {
    reset_browser_mocks();
  });

  afterEach(() => {
    document.body.innerHTML = "";
    localStorage.clear();
    vi.useRealTimers();
  });

  it("applies status studio and tag filters then clears them", async () => {
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser, { onLibraryChange }));
    await settle_browser();

    const selects = Array.from(el.querySelectorAll("select"));
    const status_select = selects.find((node) =>
      Array.from(node.options).some((opt) => opt.value === "ready")
    ) as HTMLSelectElement;
    const studio_select = selects.find((node) =>
      Array.from(node.options).some((opt) => opt.value === "StudioA")
    ) as HTMLSelectElement;
    expect(status_select).toBeTruthy();
    expect(studio_select).toBeTruthy();

    await act(async () => {
      status_select.value = "ready";
      status_select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle_browser();
    expect(
      queryLibrary.mock.calls.some(
        (call) => (call[0] as { status?: string | null }).status === "ready"
      )
    ).toBe(true);

    await act(async () => {
      studio_select.value = "StudioA";
      studio_select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle_browser();
    expect(
      queryLibrary.mock.calls.some(
        (call) => (call[0] as { studio?: string | null }).studio === "StudioA"
      )
    ).toBe(true);

    const hot_tag = Array.from(el.querySelectorAll("button")).find((node) =>
      node.textContent?.includes("Hot")
    ) as HTMLButtonElement;
    await act(async () => {
      hot_tag.click();
    });
    await settle_browser();
    expect(
      queryLibrary.mock.calls.some((call) => {
        const tags = (call[0] as { tagIds?: number[] }).tagIds;
        return Array.isArray(tags) && tags.includes(1);
      })
    ).toBe(true);

    const clear_btn = Array.from(el.querySelectorAll("button")).find((node) =>
      node.textContent?.includes("清除條件")
    ) as HTMLButtonElement;
    await act(async () => {
      clear_btn.click();
    });
    await settle_browser();
    expect(
      onLibraryChange.mock.calls.some((call) => {
        const draft = call[0] as {
          status?: string;
          studio?: string;
          tagIds?: number[];
        };
        return (
          draft.status === "" &&
          draft.studio === "" &&
          Array.isArray(draft.tagIds) &&
          draft.tagIds.length === 0
        );
      })
    ).toBe(true);
    await unmount();
  });

  it("removes one condition from its chip and keeps the rest", async () => {
    const library = {
      ...default_library_filter_draft(),
      status: "ready",
      played: "no" as const,
    };
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(
      h(FileBrowser, { library, onLibraryChange })
    );
    await settle_browser();
    const chip = el.querySelector(
      'button[title="移除「就緒」"]'
    ) as HTMLButtonElement;
    await act(async () => chip.click());
    await settle_browser();
    expect(onLibraryChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ status: "", played: "no" })
    );
    await unmount();
  });

  it("offers 確認執行 only after an organize preview", async () => {
    previewBatchOrganize.mockResolvedValue({
      items: [],
      moveCount: 0,
      skipCount: 2,
    });
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const by_text = (text: string) =>
      Array.from(el.querySelectorAll("button")).find((node) =>
        node.textContent?.startsWith(text)
      );
    expect(by_text("確認執行")).toBeUndefined();
    await act(async () => by_text("整理")!.click());
    await act(async () => by_text("預覽整理")!.click());
    await settle_browser();
    expect(by_text("確認執行")!.disabled).toBe(true);
    expect(by_text("預覽整理")).toBeUndefined();
    await unmount();
  });

  it.each([
    [undefined, "失敗 1（batch #7）"],
    [0, "失敗 1（batch #7）"],
    [1, "失敗 1，1 項結果不明，下次啟動會再確認（batch #7）"],
  ])("tells how many moves have an unknown result: %s", async (unfinished, text) => {
    previewBatchOrganize.mockResolvedValue({
      items: [{ fileId: 1, dstPath: "C:/lib/a.mp4", outcome: "move" }],
      moveCount: 1,
      skipCount: 0,
    });
    executeBatchOrganize.mockResolvedValue({
      batchId: 7,
      moved: 0,
      skipped: 0,
      failed: 1,
      planChanged: 0,
      unfinished,
      items: [],
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    for (const label of ["整理", "預覽整理", "確認執行"]) {
      const button = Array.from(el.querySelectorAll("button")).find((node) =>
        node.textContent?.startsWith(label)
      );
      await act(async () => button!.click());
      await settle_browser();
    }
    expect(el.textContent).toContain(text);
    confirm.mockRestore();
    await unmount();
  });

  it("keeps the tags and studios when the settings cannot be read", async () => {
    getSettings.mockRejectedValue("設定檔內容有誤");
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const options = Array.from(el.querySelectorAll("option"), (o) => o.value);
    expect(options).toContain("StudioA");
    expect(el.textContent).toContain("設定檔內容有誤");
    await unmount();
  });

  it("undoes the batch it asked about and asks again after a refusal", async () => {
    const ask = vi.spyOn(window, "confirm").mockReturnValue(true);
    const batch = { createdAt: "2026-01-01 00:00:00", status: "done", note: null };
    getLastUndoableOrganizeBatch.mockResolvedValueOnce({ id: 1, ...batch });
    getLastUndoableOrganizeBatch.mockResolvedValue({ id: 2, ...batch });
    undoLastOrganizeBatch.mockRejectedValue(new Error("請重新確認"));
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const click = async (text: string) => {
      const button = Array.from(el.querySelectorAll("button")).find((node) =>
        node.textContent?.startsWith(text)
      );
      await act(async () => button!.click());
      await settle_browser();
    };
    for (const id of [1, 2]) {
      await click("整理");
      await click("還原上一批");
      expect(ask.mock.lastCall![0]).toContain(`#${id}`);
      expect(undoLastOrganizeBatch).toHaveBeenLastCalledWith(id);
    }
    expect(el.textContent).toContain("請重新確認");
    ask.mockRestore();
    await unmount();
  });

  it("cancels title search debounce when clearFilters runs (#136 N6)", async () => {
    vi.useFakeTimers();
    const library = default_library_filter_draft();
    library.status = "ready";
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser, { library }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    const input = el.querySelector(
      "input[placeholder='搜尋標題或檔名']"
    ) as HTMLInputElement;
    expect(input).toBeTruthy();

    const fire_title_change = async (value: string) => {
      const react_props_key = Object.keys(input).find((key) =>
        key.startsWith("__reactProps")
      );
      expect(react_props_key).toBeTruthy();
      const react_props = (
        input as unknown as Record<
          string,
          { onChange?: (e: { target: { value: string } }) => void }
        >
      )[react_props_key!];
      await act(async () => {
        react_props.onChange?.({ target: { value } });
      });
    };

    // First debounce applies title so a pending second edit is the race under test
    await fire_title_change("alpha");
    await act(async () => {
      vi.advanceTimersByTime(250);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(
      queryLibrary.mock.calls.some(
        (call) =>
          (call[0] as { titleContains?: string | null }).titleContains ===
          "alpha"
      )
    ).toBe(true);

    await fire_title_change("stale-query");
    const clear_btn = Array.from(el.querySelectorAll("button")).find((node) =>
      node.textContent?.includes("清除條件")
    ) as HTMLButtonElement;
    expect(clear_btn.disabled).toBe(false);
    await act(async () => {
      clear_btn.click();
    });
    await act(async () => {
      vi.advanceTimersByTime(300);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(
      queryLibrary.mock.calls.some(
        (call) =>
          (call[0] as { titleContains?: string | null }).titleContains ===
          "stale-query"
      )
    ).toBe(false);
    await unmount();
  });

  it("labels select-page as 全選本頁 (#136 N7)", async () => {
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await settle_browser();
    const select_page = el.querySelector(
      "[data-testid=library-select-page]"
    ) as HTMLButtonElement;
    expect(select_page).toBeTruthy();
    expect(select_page.textContent).toContain("全選本頁");
    expect(select_page.getAttribute("aria-label")).toBe("全選本頁");

    await act(async () => {
      select_page.click();
    });
    expect(el.textContent).toContain("已選 2／篩選 2");
    await unmount();
  });

  it("syncs UI page when backend clamps out-of-range page (#136 N5)", async () => {
    queryLibrary.mockResolvedValue({
      items: [sample_item(9, "Last")],
      total: 5,
      page: 2,
      pageSize: 3,
    });
    const library = default_library_filter_draft(3);
    library.page = 99;
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(
      h(FileBrowser, { library, onLibraryChange })
    );
    await settle_browser();
    expect(el.textContent).toContain("第 2 /");
    expect(
      onLibraryChange.mock.calls.some(
        (call) => (call[0] as { page?: number }).page === 2
      )
    ).toBe(true);
    await unmount();
  });

  it("an answer that arrives after leaving does not change the filter", async () => {
    let answer = (_: unknown) => {};
    let settings = (_: unknown) => {};
    queryLibrary.mockReturnValue(new Promise((done) => (answer = done)));
    getSettings.mockReturnValue(
      new Promise((done) => (settings = done)) as never
    );
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { unmount } = await mount(h(FileBrowser, { onLibraryChange }));
    await settle_browser();
    await unmount();
    answer({ items: [], total: 0, page: 1, pageSize: 40 });
    settings({ scanDirectories: [], defaultPageSize: 100 });
    await settle_browser();
    expect(onLibraryChange).not.toHaveBeenCalled();
  });

  it("keeps a chosen 40 per page when the setting is another number", async () => {
    getSettings.mockResolvedValue({
      scanDirectories: [],
      defaultPageSize: 100,
    } as never);
    queryLibrary.mockImplementation(async (query) => ({
      items: [sample_item(1, "Alpha")],
      total: 500,
      page: query.page,
      pageSize: query.pageSize,
    }));
    const { default: FileBrowser } = await import("./FileBrowser");
    let library = default_library_filter_draft();
    const open = async () => {
      const shown = await mount(
        h(FileBrowser, {
          library,
          onLibraryChange: (next: typeof library) => (library = next),
        })
      );
      await settle_browser();
      return shown;
    };
    let { el, unmount } = await open();
    expect(library.pageSize).toBe(100);
    const size = el.querySelector(
      'select[aria-label="每頁數量"]'
    ) as HTMLSelectElement;
    await act(async () => {
      size.value = "40";
      size.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle_browser();
    await act(async () => {
      Array.from(el.querySelectorAll("button"))
        .find((node) => node.textContent?.trim() === "下一頁")!
        .click();
    });
    await settle_browser();
    expect(library).toMatchObject({ pageSize: 40, page: 2 });
    await unmount();
    ({ unmount } = await open());
    expect(library).toMatchObject({ pageSize: 40, page: 2 });
    await unmount();
  });

  it("updates filters on hashchange without rewriting hash (#141 N-d)", async () => {
    window.location.hash = "#/?status=ready&page=1";
    const onLibraryChange = vi.fn();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(
      h(FileBrowser, {
        library: {
          ...default_library_filter_draft(),
          status: "ready",
          page: 1,
        },
        onLibraryChange,
      })
    );
    await settle_browser();

    const calls_before = queryLibrary.mock.calls.length;

    await act(async () => {
      window.history.replaceState(
        null,
        "",
        `${window.location.pathname}${window.location.search}#/?status=scrape_failed&page=3`
      );
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    await settle_browser();

    expect(queryLibrary.mock.calls.length).toBeGreaterThan(calls_before);
    // One follow-up load for the new hash — not a rewrite loop
    expect(queryLibrary.mock.calls.length).toBeLessThanOrEqual(
      calls_before + 2
    );
    const last_query = queryLibrary.mock.calls[
      queryLibrary.mock.calls.length - 1
    ]?.[0] as { status?: string | null; page?: number };
    expect(last_query.status).toBe("scrape_failed");
    expect(last_query.page).toBe(3);
    // Hash listener itself does not navigate; hash stays as the back/forward target
    expect(window.location.hash).toContain("status=scrape_failed");
    expect(window.location.hash).toContain("page=3");
    const status_select = Array.from(el.querySelectorAll("select")).find(
      (node) => (node as HTMLSelectElement).value === "scrape_failed"
    );
    expect(status_select).toBeTruthy();
    await unmount();
  });

  it("hashchange cancels pending title debounce (#141 N-d / #136 N6)", async () => {
    vi.useFakeTimers();
    window.location.hash = "#/";
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    const input = el.querySelector(
      "input[placeholder='搜尋標題或檔名']"
    ) as HTMLInputElement;
    expect(input).toBeTruthy();

    const fire_title_change = async (value: string) => {
      const react_props_key = Object.keys(input).find((key) =>
        key.startsWith("__reactProps")
      );
      expect(react_props_key).toBeTruthy();
      const react_props = (
        input as unknown as Record<
          string,
          { onChange?: (e: { target: { value: string } }) => void }
        >
      )[react_props_key!];
      await act(async () => {
        react_props.onChange?.({ target: { value } });
      });
    };

    const calls_before_type = queryLibrary.mock.calls.length;
    await fire_title_change("stale-title");
    await act(async () => {
      // Debounce not fired yet
      vi.advanceTimersByTime(100);
    });

    await act(async () => {
      window.history.replaceState(
        null,
        "",
        `${window.location.pathname}${window.location.search}#/?status=ready&page=2`
      );
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    const calls_after_hash = queryLibrary.mock.calls.length;
    expect(calls_after_hash).toBeGreaterThan(calls_before_type);

    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    // Stale debounce must not fire another query after hash sync
    expect(queryLibrary.mock.calls.length).toBe(calls_after_hash);
    expect(
      queryLibrary.mock.calls.some(
        (call) =>
          (call[0] as { titleContains?: string | null }).titleContains ===
          "stale-title"
      )
    ).toBe(false);
    const last_query = queryLibrary.mock.calls[
      queryLibrary.mock.calls.length - 1
    ]?.[0] as {
      status?: string | null;
      titleContains?: string | null;
      page?: number;
    };
    expect(last_query.status).toBe("ready");
    expect(last_query.page).toBe(2);
    expect(last_query.titleContains).toBeNull();
    await unmount();
  });

  it("refreshes filter options after scan and pipeline events (#136 N8)", async () => {
    vi.useFakeTimers();
    const { default: FileBrowser } = await import("./FileBrowser");
    const { el, unmount } = await mount(h(FileBrowser));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(listen_handlers.has("scan-phash-progress")).toBe(true);
    expect(listen_handlers.has("watcher-pipeline-progress")).toBe(true);

    const tags_before = listTags.mock.calls.length;
    const studios_before = listStudios.mock.calls.length;

    await act(async () => {
      listen_handlers.get("scan-phash-progress")?.({
        payload: {
          completed: 1,
          total: 1,
          current_path: null,
          file_id: 1,
          phase: "finished",
        },
      });
      vi.advanceTimersByTime(300);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(listTags.mock.calls.length).toBeGreaterThan(tags_before);
    expect(listStudios.mock.calls.length).toBeGreaterThan(studios_before);

    listTags.mockResolvedValueOnce([
      { id: 1, name: "Hot", category: "Tag" },
      { id: 3, name: "NewTag", category: "Tag" },
    ]);
    listStudios.mockResolvedValueOnce(["StudioA", "StudioB"]);
    const tags_mid = listTags.mock.calls.length;
    await act(async () => {
      listen_handlers.get("watcher-pipeline-progress")?.({
        payload: {
          fileId: 1,
          step: "done",
          status: "ok",
          message: null,
          newPath: null,
        },
      });
      vi.advanceTimersByTime(300);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(listTags.mock.calls.length).toBeGreaterThan(tags_mid);
    expect(el.textContent).toContain("NewTag");
    expect(el.textContent).toContain("StudioB");
    await unmount();
  });
});
