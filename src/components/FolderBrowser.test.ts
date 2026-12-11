import { act } from "react";
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { default_library_filter_draft } from "../utils/libraryQuery";

const getFolderTree = vi.fn();

vi.mock("../api", () => ({
  getFolderTree: () => getFolderTree(),
}));

describe("FolderBrowser", () => {
  beforeEach(() => {
    window.location.hash = "#/folders";
    getFolderTree.mockReset();
    getFolderTree.mockResolvedValue([
      {
        path: "/videos",
        name: "videos",
        directCount: 1,
        totalCount: 2,
        children: [
          {
            path: "/videos/movies",
            name: "movies",
            directCount: 1,
            totalCount: 1,
            children: [],
          },
        ],
      },
    ]);
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("loads folder tree and navigates to library path filter", async () => {
    const { default: FolderBrowser } = await import("./FolderBrowser");
    const { el, unmount } = await mount(
      h(FolderBrowser, { library: default_library_filter_draft() })
    );
    await flush();
    expect(getFolderTree).toHaveBeenCalled();
    expect(el.textContent).toContain("videos");
    expect(el.textContent).toContain("movies");

    const button = Array.from(el.querySelectorAll("button")).find((node) =>
      node.textContent?.includes("movies")
    );
    expect(button).toBeTruthy();
    await act(async () => {
      button?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flush();
    expect(window.location.hash).toContain("path=");
    expect(decodeURIComponent(window.location.hash)).toContain("/videos/movies");
    await unmount();
  });

  it("shows empty and error states", async () => {
    getFolderTree.mockResolvedValueOnce([]);
    const { default: FolderBrowser } = await import("./FolderBrowser");
    const empty = await mount(
      h(FolderBrowser, { library: default_library_filter_draft() })
    );
    await flush();
    expect(empty.el.textContent).toContain("尚無已入庫路徑");
    await empty.unmount();

    getFolderTree.mockRejectedValueOnce(new Error("tree boom"));
    const again = await mount(
      h(FolderBrowser, { library: default_library_filter_draft() })
    );
    await flush();
    expect(again.el.textContent).toContain("tree boom");
    expect(again.el.textContent).not.toContain("尚無已入庫路徑");
    await again.unmount();

    getFolderTree.mockRejectedValueOnce("tauri string reject");
    const string_err = await mount(
      h(FolderBrowser, { library: default_library_filter_draft() })
    );
    await flush();
    expect(string_err.el.textContent).toContain("tauri string reject");
    expect(string_err.el.textContent).not.toContain("尚無已入庫路徑");
    await string_err.unmount();
  });
});
