import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  default_library_filter_draft,
  draft_to_library_query,
} from "./utils/libraryQuery";
import { confirm_discard_changes } from "./utils/unsavedChanges";
import { flush, h, mount } from "./test/domRender";

const uhd = { ...default_library_filter_draft(), minLongSide: 3200 };
const api = vi.hoisted(() => ({
  queryLibrary: vi.fn(),
  getSettings: vi.fn(),
  saveSettings: vi.fn(),
  updateFileMetadata: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("./api", async (importOriginal) => {
  // Nothing may reach the real back end
  const names = Object.keys(await importOriginal<object>());
  const file = {
    file: {
      id: 5,
      path: "C:/videos/5.mp4",
      size: 1,
      created_at: "2024-01-01",
      phash: null,
      status: "ready",
    },
    metadata: null,
    tags: [],
    sourceIds: [],
  };
  const lists = {
    listSmartLists: async () => [
      { id: 7, name: "4K", query: draft_to_library_query(uhd), origin: "user" },
    ],
    getFileDetail: async () => file,
    queryLibraryPendingCounts: async () => ({ all: 1 }),
    queryCodecDistribution: async () => ({
      videoCodecs: [],
      audioCodecs: [],
      containers: [],
    }),
    getWatcherStatus: async () => ({ running: false, watchedPaths: [] }),
    testNumberRules: async () => ({ errors: [], number: null, rule: null }),
    getErrorLogs: async () => [],
    getLibraryDataVersion: async () => 1,
    countNewReleases: async () => 0,
    getBackupDir: async () => "C:/backups",
  };
  const quiet = Object.fromEntries(
    names.map((name) => [
      name,
      async () => (name.startsWith("list") || name === "takeLinkNotices" ? [] : null),
    ])
  );
  return { ...quiet, ...lists, ...api };
});

const settle = async () => {
  for (let i = 0; i < 4; i++) {
    // Hash changes arrive as their own task
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await flush();
  }
};

let el: HTMLElement;
let unmount: () => Promise<void>;
const open_app = async (hash: string) => {
  window.history.replaceState(null, "", hash);
  const { default: App } = await import("./App");
  ({ el, unmount } = await mount(h(App)));
  await settle();
};
const route = () =>
  el.querySelector("[data-route]")!.getAttribute("data-route");
const nav = async (title: string) => {
  await act(async () =>
    el.querySelector<HTMLButtonElement>(`button[title="${title}"]`)!.click()
  );
  await settle();
};
const button = async (text: string) => {
  await act(async () =>
    Array.from(el.querySelectorAll("button"))
      .find((node) => node.textContent?.trim() === text)!
      .click()
  );
  await settle();
};
/** What the browser does on Back: the address changes, then everyone hears of it */
const back_to = async (hash: string) => {
  await act(async () => {
    window.history.replaceState(null, "", hash);
    window.dispatchEvent(new HashChangeEvent("hashchange"));
  });
  await settle();
};
const type_summary = async (text: string) => {
  const field = el.querySelector("textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      "value"
    )!.set!.call(field, text);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  api.queryLibrary
    .mockReset()
    .mockImplementation(async (q: { page?: number; pageSize?: number }) => ({
      items: [],
      total: 0,
      page: q.page ?? 1,
      pageSize: q.pageSize ?? 40,
    }));
  api.getSettings.mockReset().mockResolvedValue({ scanDirectories: [] });
});
afterEach(async () => {
  await unmount();
  vi.restoreAllMocks();
});

describe("片庫 and Back leave the old filter behind", () => {
  it.each([
    ["待處理", 40],
    ["4K", 40],
    ["待處理", 80],
    ["4K", 80],
  ])("%s with %i per page", async (from, size) => {
    await open_app(size === 40 ? "#/" : `#/?pageSize=${size}`);
    const start = route();
    await nav(from);
    expect(route()).not.toBe(start);
    await nav("片庫");
    expect(route()).toBe(start);
    expect(api.queryLibrary).toHaveBeenLastCalledWith(
      expect.objectContaining({
        pendingKind: null,
        minLongSide: null,
        pageSize: size,
      })
    );
    expect(
      el.querySelector('button[title="片庫"]')!.getAttribute("aria-current")
    ).toBe("page");
  });

  it.each([40, 80])("Back to a bare address, %i per page", async (size) => {
    const kept = size === 40 ? "" : `&pageSize=${size}`;
    await open_app(`#/?pending=all${kept}`);
    await back_to("#/");
    expect(route()).toBe(size === 40 ? "#/" : `#/?pageSize=${size}`);
    expect(api.queryLibrary).toHaveBeenLastCalledWith(
      expect.objectContaining({ pendingKind: null, pageSize: size })
    );
  });
});

describe("unsaved edits", () => {
  let answer: boolean;
  let confirm: ReturnType<typeof vi.fn>;
  beforeEach(() => {
    answer = false;
    confirm = vi.fn(async () => answer);
    vi.spyOn(window, "confirm").mockImplementation(confirm as never);
  });

  const edit_file = async () => {
    await open_app("#/files/5?tab=metadata");
    await button("編輯");
    await type_summary("long summary");
  };
  const tick = async (section: string) =>
    act(async () =>
      el
        .querySelector<HTMLInputElement>(
          `[data-section="${section}"] input[type=checkbox]`
        )!
        .click()
    );
  const edit_settings = async () => {
    await open_app("#/settings");
    await tick("AI 接口");
  };

  it.each([
    ["the detail page", edit_file, "#/files/5?tab=metadata"],
    ["設定", edit_settings, "#/settings"],
  ])("%s asks before the sidebar leaves it", async (_, edit, here) => {
    await edit();
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm).toHaveBeenCalledWith(expect.stringContaining("未儲存"));
    expect(window.location.hash).toBe(here);
    expect(route()).toBe(here);

    answer = true;
    await nav("錯誤日誌");
    expect(confirm, "asked once per try").toHaveBeenCalledTimes(2);
    expect(route()).toBe("#/errors");
    await nav("片庫");
    expect(confirm).toHaveBeenCalledTimes(2);
  });

  it("Back asks too, and staying keeps the text and the address", async () => {
    await edit_file();
    await back_to("#/errors");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(window.location.hash).toBe("#/files/5?tab=metadata");
    expect(el.querySelector("textarea")!.value).toBe("long summary");
    answer = true;
    await back_to("#/errors");
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(route()).toBe("#/errors");
  });

  it("another tab of the same video does not ask", async () => {
    await edit_file();
    await button("播放與概覽");
    expect(confirm).not.toHaveBeenCalled();
    await button("元資料");
    expect(el.querySelector("textarea")!.value).toBe("long summary");
  });

  it.each([
    ["影片資料", edit_file, "儲存", api.updateFileMetadata],
    ["設定", edit_settings, "儲存設定", api.saveSettings],
  ])("%s: leaving while it saves says so", async (_, edit, save, call) => {
    vi.spyOn(window, "alert").mockImplementation(() => {});
    let fail: (reason: string) => void = () => {};
    call.mockReturnValue(new Promise((_, reject) => (fail = reject)));
    await edit();
    const here = route();
    await button(save);
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm).toHaveBeenCalledWith(
      expect.stringContaining("儲存還沒完成")
    );
    expect(route()).toBe(here);

    await act(async () => fail("db locked"));
    await settle();
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenLastCalledWith(
      expect.stringContaining("有未儲存的修改")
    );
    expect(route()).toBe(here);
  });

  it("影片資料: nothing can be typed into a save already on its way", async () => {
    vi.spyOn(window, "alert").mockImplementation(() => {});
    let fail: (reason: string) => void = () => {};
    api.updateFileMetadata.mockReturnValue(
      new Promise((_, reject) => (fail = reject))
    );
    await edit_file();
    const fields = () =>
      Array.from(
        el.querySelectorAll<HTMLInputElement>("textarea, input[type=text]")
      ).map((field) => field.disabled);
    expect(fields()).toEqual(Array(5).fill(false));
    await button("儲存");
    expect(fields()).toEqual(Array(5).fill(true));
    await act(async () => fail("db locked"));
    await settle();
    expect(fields()).toEqual(Array(5).fill(false));
    expect(el.querySelector("textarea")!.value).toBe("long summary");
  });

  it("設定: a change made after 儲存設定 is not part of that save", async () => {
    api.saveSettings.mockReturnValue(new Promise(() => {}));
    await edit_settings();
    await button("儲存設定");
    await tick("新作檢查");
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenLastCalledWith(
      expect.stringContaining("有未儲存的修改")
    );
  });

  it("the page already open does not ask, and stays protected", async () => {
    // The address leaves the page size out, so it differs from the route
    sessionStorage.setItem("idam.libraryFilter", "pageSize=80");
    await edit_settings();
    expect(window.location.hash).toBe("#/settings");
    await nav("設定");
    expect(confirm).not.toHaveBeenCalled();
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(route()).toContain("#/settings");
  });

  it("edits made after giving up but not leaving are protected", async () => {
    await edit_settings();
    answer = true;
    await confirm_discard_changes();
    answer = false;
    await tick("新作檢查");
    await nav("錯誤日誌");
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(route()).toBe("#/settings");
  });

  it("text put back to what it was is nothing to lose", async () => {
    await edit_file();
    await type_summary("");
    await nav("錯誤日誌");
    expect(confirm).not.toHaveBeenCalled();
    expect(route()).toBe("#/errors");
  });

  it("nothing to lose, nothing asked", async () => {
    await edit_file();
    await button("取消");
    await nav("設定");
    await nav("片庫");
    expect(confirm).not.toHaveBeenCalled();
    expect(route()).toBe("#/");
  });
});
