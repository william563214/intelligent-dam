import { act } from "react";
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { default_library_filter_draft } from "../utils/libraryQuery";

const listTagCategories = vi.fn();
const listActorCategories = vi.fn();
const listStudioCategories = vi.fn();

vi.mock("../api", () => ({
  listTagCategories: (arg: unknown) => listTagCategories(arg),
  listActorCategories: (arg: unknown) => listActorCategories(arg),
  listStudioCategories: (arg: unknown) => listStudioCategories(arg),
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

    listActorCategories.mockRejectedValueOnce(new Error("boom"));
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
