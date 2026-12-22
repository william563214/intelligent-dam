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

  it("opens a list as a filter and keeps the page size", async () => {
    const onOpen = vi.fn();
    const { el: container, unmount } = await mount(
      h(SmartListBar, { filter: default_library_filter_draft(80), onOpen })
    );
    await flush();
    act(() => button(container, "4K").click());
    expect(onOpen).toHaveBeenCalledWith({ ...uhd, pageSize: 80 });
    expect(button(container, "存成片單").disabled).toBe(true);
    await unmount();
  });

  it("marks the list matching the current filter and offers an update after edits", async () => {
    const view = await mount(h(SmartListBar, { filter: uhd, onOpen: vi.fn() }));
    await flush();
    const chip = button(view.el, "4K");
    expect(chip.getAttribute("aria-pressed")).toBe("true");
    await view.unmount();

    api.updateSmartList.mockResolvedValue(list);
    const edited = await mount(
      h(SmartListBar, { filter: { ...uhd, minRating: 4 }, onOpen: vi.fn() })
    );
    await flush();
    act(() => button(edited.el, "4K").click());
    act(() => button(edited.el, "更新「4K」").click());
    await flush();
    expect(api.updateSmartList).toHaveBeenCalledWith(7, {
      query: expect.objectContaining({ minRating: 4, minLongSide: 3200 }),
    });
    await edited.unmount();
  });
});
