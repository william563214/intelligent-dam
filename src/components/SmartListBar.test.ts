import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SmartList } from "../types";
import {
  default_library_filter_draft,
  draft_to_library_query,
} from "../utils/libraryQuery";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({
  listSmartLists: vi.fn(),
  createSmartList: vi.fn(),
  updateSmartList: vi.fn(),
  deleteSmartList: vi.fn(),
}));
vi.mock("../api", () => api);

import SmartListBar from "./SmartListBar";

const uhd = { ...default_library_filter_draft(), minLongSide: 3200 };
const list: SmartList = {
  id: 7,
  name: "4K",
  query: draft_to_library_query(uhd),
  origin: "user",
  createdAt: "",
  updatedAt: "",
};

function button(container: HTMLElement, text: string): HTMLButtonElement {
  const found = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes(text)
  );
  if (!found) throw new Error(`button not found: ${text}`);
  return found;
}

describe("SmartListBar", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.listSmartLists.mockResolvedValue([list]);
  });

  it("shows nothing without a filter", async () => {
    const { el, unmount } = await mount(
      h(SmartListBar, { filter: default_library_filter_draft(80) })
    );
    await flush();
    expect(el.textContent).toBe("");
    await unmount();
  });

  it("offers to update the opened list after its filter is edited", async () => {
    api.updateSmartList.mockResolvedValue(list);
    const { el, root, unmount } = await mount(h(SmartListBar, { filter: uhd }));
    await flush();
    expect(el.textContent).not.toContain("存成片單");
    act(() =>
      root.render(h(SmartListBar, { filter: { ...uhd, minRating: 4 } }))
    );
    act(() => button(el, "更新「4K」").click());
    await flush();
    expect(api.updateSmartList).toHaveBeenCalledWith(7, {
      query: expect.objectContaining({ minRating: 4, minLongSide: 3200 }),
    });
    await unmount();
  });

  it("closes the rename form when another list opens", async () => {
    const rated = { ...default_library_filter_draft(), minRating: 4 };
    api.listSmartLists.mockResolvedValue([
      list,
      { ...list, id: 8, name: "Best", query: draft_to_library_query(rated) },
    ]);
    const { el, root, unmount } = await mount(h(SmartListBar, { filter: uhd }));
    await flush();
    act(() => button(el, "重新命名").click());
    act(() =>
      root.render(h(SmartListBar, { filter: { ...uhd, minRating: 5 } }))
    );
    expect(el.querySelector("form"), "only the filter was edited").toBeTruthy();
    act(() => root.render(h(SmartListBar, { filter: rated })));
    await flush();
    expect(el.querySelector("form")).toBeNull();
    act(() => button(el, "重新命名").click());
    expect(el.querySelector("input")!.value).toBe("Best");
    await unmount();
  });
});
