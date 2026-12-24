import { act } from "react";
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { default_library_filter_draft } from "../utils/libraryQuery";

const listTagCategories = vi.fn();
const listActorCategories = vi.fn();
const listStudioCategories = vi.fn();
const previewNameMerge = vi.fn();
const mergeNames = vi.fn();

vi.mock("../api", () => ({
  listTagCategories: (arg: unknown) => listTagCategories(arg),
  listActorCategories: (arg: unknown) => listActorCategories(arg),
  listStudioCategories: (arg: unknown) => listStudioCategories(arg),
  // A feed can have the title of a studio
  listFollows: async () => [
    { id: 9, kind: "studio", source: "feed", name: "StudioX" },
  ],
  followName: vi.fn(),
  searchFollowCandidates: vi.fn(),
  unfollow: vi.fn(),
  lastNameMerge: async () => null,
  previewNameMerge: (...args: unknown[]) => previewNameMerge(...args),
  mergeNames: (...args: unknown[]) => mergeNames(...args),
  undoNameMerge: vi.fn(),
}));

describe("CategoryBrowser", () => {
  beforeEach(() => {
    window.location.hash = "#/tags";
    listTagCategories.mockReset();
    listActorCategories.mockReset();
    listStudioCategories.mockReset();
    listTagCategories.mockResolvedValue([
      { id: 1, name: "Cool", fileCount: 2 },
      { id: 2, name: "Hot", fileCount: 1 },
    ]);
    listActorCategories.mockResolvedValue([
      { id: 3, name: "Ann", fileCount: 4 },
    ]);
    listStudioCategories.mockResolvedValue([
      { name: "StudioX", fileCount: 5 },
    ]);
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("loads tag categories and navigates to library filter", async () => {
    const { default: CategoryBrowser } = await import("./CategoryBrowser");
    const { el, unmount } = await mount(
      h(CategoryBrowser, {
        kind: "tags",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    expect(listTagCategories).toHaveBeenCalled();
    expect(el.textContent).toContain("Cool");
    expect(el.textContent).toContain("2");

    const button = Array.from(el.querySelectorAll("button")).find((node) =>
      node.textContent?.includes("Cool")
    );
    expect(button).toBeTruthy();
    await act(async () => {
      button?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flush();
    expect(window.location.hash).toContain("tags=1");
    await unmount();
  });

  it("merges two picked actors only after confirmation", async () => {
    listActorCategories.mockResolvedValue([
      { id: 3, name: "Ann", fileCount: 4, aliases: ["Annie"] },
      { id: 4, name: "安", fileCount: 1 },
    ]);
    const outcome = {
      id: 1,
      kind: "actor",
      canonical: "安",
      mergedNames: ["Ann"],
      affectedFiles: 4,
    };
    previewNameMerge.mockResolvedValue(outcome);
    mergeNames.mockResolvedValue(outcome);
    // As in the app, where the dialog plugin answers with a Promise
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    const { default: CategoryBrowser } = await import("./CategoryBrowser");
    const { el, unmount } = await mount(
      h(CategoryBrowser, {
        kind: "actors",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    expect(el.textContent).toContain("別名：Annie");
    const boxes = el.querySelectorAll<HTMLInputElement>("input[type=checkbox]");
    await act(async () => boxes[1].click());
    await act(async () => boxes[0].click());
    const merge = () =>
      Array.from(el.querySelectorAll("button")).find(
        (node) => node.textContent === "合併"
      );
    await act(async () => merge()?.click());
    await flush();
    expect(confirm.mock.calls[0][0]).toContain("更新 4 部影片");
    expect(mergeNames).not.toHaveBeenCalled();

    answer = true;
    await act(async () => merge()?.click());
    await flush();
    expect(mergeNames).toHaveBeenCalledWith("actor", ["安", "Ann"], "安");
    confirm.mockRestore();
    await unmount();
  });

  it("does not take a feed for the studio of the same name", async () => {
    const { default: CategoryBrowser } = await import("./CategoryBrowser");
    const { el, unmount } = await mount(
      h(CategoryBrowser, {
        kind: "studios",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    expect(el.querySelector('[aria-label="追蹤 StudioX"]')).not.toBeNull();
    await unmount();
  });

  it("shows empty and error states", async () => {
    listStudioCategories.mockResolvedValueOnce([]);
    const { default: CategoryBrowser } = await import("./CategoryBrowser");
    const { el, unmount } = await mount(
      h(CategoryBrowser, {
        kind: "studios",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    expect(el.textContent).toContain("尚無資料");
    await unmount();

    // Commands reject with a plain string
    listActorCategories.mockRejectedValueOnce("boom");
    const again = await mount(
      h(CategoryBrowser, {
        kind: "actors",
        library: default_library_filter_draft(),
      })
    );
    await flush();
    expect(again.el.textContent).toContain("boom");
    await again.unmount();
  });
});
