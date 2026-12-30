import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { on_library_changed } from "../utils/libraryChanged";

const api = vi.hoisted(() => ({ takeLinkNotices: vi.fn() }));
const events = vi.hoisted(() => ({
  handler: null as null | (() => void),
  stop: vi.fn(),
}));
vi.mock("../api", () => api);
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (_name: string, handler: () => void) => {
    events.handler = handler;
    return events.stop;
  },
}));

import LinkNotices from "./LinkNotices";

describe("LinkNotices", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.takeLinkNotices.mockResolvedValue([]);
  });

  it("shows the link that started the program and later ones", async () => {
    const changed = vi.fn();
    const stop = on_library_changed(changed);
    api.takeLinkNotices.mockResolvedValueOnce([
      { ok: true, message: "已把 SSNI-644 加入想要清單" },
    ]);
    const { el, unmount } = await mount(h(LinkNotices));
    await flush();
    expect(el.textContent).toContain("SSNI-644");
    expect(changed).toHaveBeenCalledTimes(1);

    api.takeLinkNotices.mockResolvedValueOnce([
      { ok: false, message: "已拒絕一個不支援的瀏覽器連結" },
    ]);
    await act(async () => events.handler?.());
    await flush();
    expect(el.querySelectorAll("p")).toHaveLength(2);
    expect(el.textContent).toContain("已拒絕");
    // A refused link changed nothing, so nothing is reloaded
    expect(changed).toHaveBeenCalledTimes(1);
    await unmount();
    expect(events.stop).toHaveBeenCalled();
    stop();
  });

  it("leaves the result of a restore to the page that asked for it", async () => {
    const changed = vi.fn();
    const stop = on_library_changed(changed);
    const done = { ok: true, message: "還原完成", restore: true };
    const page = document.createElement("section");
    page.setAttribute("data-restore-shown", "true");
    document.body.append(page);
    api.takeLinkNotices.mockResolvedValueOnce([done]);
    const { el, unmount } = await mount(h(LinkNotices));
    await flush();
    expect(el.textContent).toBe("");
    expect(changed).toHaveBeenCalledTimes(1);

    // The user has left it
    page.remove();
    api.takeLinkNotices.mockResolvedValueOnce([done]);
    await act(async () => events.handler?.());
    await flush();
    expect(el.textContent).toContain("還原完成");
    await unmount();
    stop();
  });

  it("goes away by itself", async () => {
    vi.useFakeTimers();
    try {
      api.takeLinkNotices.mockResolvedValueOnce([{ ok: true, message: "好" }]);
      const { el, unmount } = await mount(h(LinkNotices));
      await act(async () => vi.advanceTimersByTimeAsync(10));
      expect(el.textContent).toContain("好");
      await act(async () => vi.advanceTimersByTimeAsync(9000));
      expect(el.textContent).toBe("");
      await unmount();
    } finally {
      vi.useRealTimers();
    }
  });
});
