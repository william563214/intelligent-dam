import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { parse_app_route } from "../utils/appRoute";
import { notify_library_changed } from "../utils/libraryChanged";
import {
  default_library_filter_draft,
  draft_to_library_query,
  empty_library_pending_counts,
} from "../utils/libraryQuery";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({
  listSmartLists: vi.fn(),
  queryLibraryPendingCounts: vi.fn(),
  countNewReleases: vi.fn(async () => 3),
}));
vi.mock("../api", () => api);

import Sidebar from "./Sidebar";

const uhd = { ...default_library_filter_draft(), minLongSide: 3200 };

function item(el: HTMLElement, title: string): HTMLButtonElement {
  const found = el.querySelector<HTMLButtonElement>(`button[title="${title}"]`);
  if (!found) throw new Error(`item not found: ${title}`);
  return found;
}

describe("Sidebar", () => {
  beforeEach(() => {
    localStorage.clear();
    window.location.hash = "#/";
    api.listSmartLists.mockResolvedValue([
      { id: 7, name: "4K", query: draft_to_library_query(uhd), origin: "user" },
    ]);
    api.queryLibraryPendingCounts.mockResolvedValue({
      ...empty_library_pending_counts(),
      all: 12,
    });
  });

  it("opens a smart list and the inbox, and 片庫 leaves them", async () => {
    const plain = await mount(
      h(Sidebar, { route: parse_app_route("#/?status=ready") })
    );
    await flush();
    expect(item(plain.el, "片庫").getAttribute("aria-current")).toBe("page");
    expect(item(plain.el, "待處理").textContent).toContain("12");
    expect(item(plain.el, "新作").textContent).toContain("3");
    act(() => item(plain.el, "4K").click());
    expect(window.location.hash).toContain("minLongSide=3200");
    act(() => item(plain.el, "待處理").click());
    expect(window.location.hash).toContain("pending=all");
    expect(window.location.hash).not.toContain("minLongSide");
    act(() => item(plain.el, "片庫").click());
    expect(window.location.hash).toContain("status=ready");
    await plain.unmount();

    const listed = await mount(
      h(Sidebar, { route: parse_app_route("#/?minLongSide=3200&page=2") })
    );
    await flush();
    expect(item(listed.el, "4K").getAttribute("aria-current")).toBe("page");
    expect(item(listed.el, "片庫").getAttribute("aria-current")).toBeNull();
    act(() => item(listed.el, "片庫").click());
    expect(window.location.hash).not.toContain("minLongSide");
    await listed.unmount();
  });

  it("reloads after a library change", async () => {
    const { el, unmount } = await mount(
      h(Sidebar, { route: parse_app_route("#/") })
    );
    await flush();
    api.listSmartLists.mockResolvedValue([]);
    act(() => notify_library_changed());
    await flush();
    expect(el.querySelector('button[title="4K"]')).toBeNull();
    await unmount();
  });

  it("switches and remembers the theme", async () => {
    const { el, unmount } = await mount(
      h(Sidebar, { route: parse_app_route("#/") })
    );
    act(() => item(el, "切換淺色").click());
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(localStorage.getItem("idam.theme")).toBe("light");
    expect(item(el, "切換深色")).toBeTruthy();
    await unmount();
  });
});
