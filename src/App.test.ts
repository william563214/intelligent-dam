import { act } from "react";
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import {
  format_app_route,
  parse_app_route,
} from "./utils/appRoute";
import { default_library_filter_draft } from "./utils/libraryQuery";
import { flush, h, mount } from "./test/domRender";

const queryLibrary = vi.fn();
const queryLibraryPendingCounts = vi.fn();
const listTags = vi.fn(async () => []);
const listStudios = vi.fn(async () => []);
const listTagCategories = vi.fn();
const listActorCategories = vi.fn();
const listStudioCategories = vi.fn();
const getFolderTree = vi.fn();
const getSettings = vi.fn(async () => ({ scanDirectories: [] }));
const getLastUndoableOrganizeBatch = vi.fn(async () => null);

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

vi.mock("./api", () => ({
  takeLinkNotices: vi.fn(async () => []),
  countNewReleases: async () => 0,
  listFollows: async () => [],
  listSmartLists: async () => [],
  getLibraryDataVersion: async () => 1,
  queryLibrary: (arg: unknown) => queryLibrary(arg),
  queryLibraryPendingCounts: (arg: unknown) => queryLibraryPendingCounts(arg),
  listTags: () => listTags(),
  listStudios: () => listStudios(),
  listTagCategories: (arg: unknown) => listTagCategories(arg),
  listActorCategories: (arg: unknown) => listActorCategories(arg),
  listStudioCategories: (arg: unknown) => listStudioCategories(arg),
  getFolderTree: () => getFolderTree(),
  getSettings: () => getSettings(),
  getLastUndoableOrganizeBatch: () => getLastUndoableOrganizeBatch(),
  enqueuePipelineJobs: vi.fn(),
  executeBatchOrganize: vi.fn(),
  organizeEligibleFiles: vi.fn(),
  previewBatchOrganize: vi.fn(),
  undoLastOrganizeBatch: vi.fn(),
}));

vi.mock("./components/ManualOrganize", () => ({
  default: () => h("div", null, "OrganizeMock"),
}));
vi.mock("./components/Settings", () => ({
  default: () => h("div", null, "SettingsMock"),
}));
vi.mock("./components/ErrorLogPanel", () => ({
  default: () => h("div", null, "ErrorsMock"),
}));
vi.mock("./components/FileDetailPage", () => ({
  default: (props: { fileId: number }) =>
    h("div", { "data-testid": "detail" }, `FileDetailMock:${props.fileId}`),
}));

describe("App hash routing", () => {
  beforeEach(() => {
    window.location.hash = "";
    sessionStorage.clear();
    queryLibrary.mockReset();
    queryLibraryPendingCounts.mockReset();
    listTagCategories.mockReset();
    listActorCategories.mockReset();
    listStudioCategories.mockReset();
    getFolderTree.mockReset();
    queryLibrary.mockImplementation(async (query: { page?: number | null; pageSize?: number | null }) => ({
      items: [],
      total: 0,
      page: query?.page ?? 1,
      pageSize: query?.pageSize ?? 40,
    }));
    queryLibraryPendingCounts.mockResolvedValue({
      all: 0,
      review: 0,
      candidates: 0,
      scrapeFailed: 0,
      suspectedDuplicate: 0,
      pathCollision: 0,
      missing: 0,
    });
    listTags.mockResolvedValue([]);
    listStudios.mockResolvedValue([]);
    listTagCategories.mockResolvedValue([]);
    listActorCategories.mockResolvedValue([]);
    listStudioCategories.mockResolvedValue([]);
    getFolderTree.mockResolvedValue([]);
    getSettings.mockResolvedValue({ scanDirectories: [] });
    getLastUndoableOrganizeBatch.mockResolvedValue(null);
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("parses browser and detail routes used by App", () => {
    expect(parse_app_route("#/").kind).toBe("tab");
    expect(parse_app_route("#/files/3").kind).toBe("file");
    expect(
      format_app_route({
        kind: "tab",
        tab: "organize",
        library: default_library_filter_draft(),
      })
    ).toBe("#/organize");
    expect(
      format_app_route({
        kind: "tab",
        tab: "tags",
        library: default_library_filter_draft(),
      })
    ).toBe("#/tags");
    expect(parse_app_route("#/studios").kind).toBe("tab");
    expect(parse_app_route("#/actors").kind).toBe("tab");
    expect(parse_app_route("#/folders").kind).toBe("tab");
    expect(
      format_app_route({
        kind: "tab",
        tab: "folders",
        library: default_library_filter_draft(),
      })
    ).toBe("#/folders");
  });

  it("renders taxonomy tabs from hash routes (#101)", async () => {
    listTagCategories.mockResolvedValue([
      { id: 8, name: "Cool", fileCount: 2 },
    ]);
    window.location.hash = "#/tags";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    expect(el.textContent).toContain("標籤");
    expect(el.textContent).toContain("Cool");
    expect(listTagCategories).toHaveBeenCalled();
    await unmount();
  });

  it("renders folders tab from hash route (#100)", async () => {
    getFolderTree.mockResolvedValue([
      {
        path: "/videos",
        name: "videos",
        directCount: 1,
        totalCount: 1,
        children: [],
      },
    ]);
    window.location.hash = "#/folders";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    expect(el.textContent).toContain("資料夾");
    expect(el.textContent).toContain("videos");
    expect(getFolderTree).toHaveBeenCalled();
    await unmount();
  });

  it("renders detail route content from the hash", async () => {
    window.location.hash = "#/files/21";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    expect(el.textContent).toContain("FileDetailMock:21");
    expect(el.textContent).toContain("Intelligent DAM");
    await unmount();
  });

  it("renders library tab and restores filters on hashchange (S7)", async () => {
    window.location.hash = "#/";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    expect(el.textContent).toContain("片庫");

    await act(async () => {
      window.history.replaceState(
        null,
        "",
        `${window.location.pathname}${window.location.search}#/?status=ready&page=2`
      );
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    await flush();
    const route_el = el.querySelector("[data-route]");
    expect(route_el?.getAttribute("data-route")).toContain("status=ready");
    expect(route_el?.getAttribute("data-route")).toContain("page=2");
    await unmount();
  });

  it("does not throw on malformed hash (S2/S7)", async () => {
    window.location.hash = "#/";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    await act(async () => {
      window.history.replaceState(null, "", `${window.location.pathname}#//`);
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    await flush();
    expect(el.textContent).toContain("Intelligent DAM");
    expect(el.querySelector("[data-route]")?.getAttribute("data-route")).toBe(
      "#/"
    );
    await unmount();
  });

  it("queryLibrary is called once per filter load when onLibraryChange is stable (S1)", async () => {
    window.location.hash = "#/";
    const { default: App } = await import("./App");
    const { el, unmount } = await mount(h(App));
    await flush();
    await flush();
    await flush();

    const after_mount = queryLibrary.mock.calls.length;
    expect(after_mount).toBe(1);

    const select = Array.from(el.querySelectorAll("select")).find((node) =>
      (node.textContent || "").includes("就緒")
    ) as HTMLSelectElement | undefined;

    expect(select).toBeTruthy();
    await act(async () => {
      select!.value = "ready";
      select!.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    await flush();

    // One additional query for the filter change — not a double fire from unstable callback
    expect(queryLibrary.mock.calls.length - after_mount).toBe(1);
    await unmount();
  });
});
