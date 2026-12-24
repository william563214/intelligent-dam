import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { default_library_filter_draft } from "../utils/libraryQuery";

const api = vi.hoisted(() => ({
  getPlayWall: vi.fn(),
  listSubtitles: vi.fn(async () => []),
  openWithDefaultPlayer: vi.fn(async () => {}),
  preparePlayback: vi.fn(),
  recordPlay: vi.fn(async () => {}),
}));
const win = vi.hoisted(() => ({ setFullscreen: vi.fn(async () => {}) }));
vi.mock("../api", () => api);
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => win }));

import PlayWall from "./PlayWall";

const version = (fileId: number, part: string | null) => ({
  fileId,
  fileName: `${fileId}.mp4`,
  part,
  width: 1920,
  height: 1080,
});
const two_parts = {
  number: "ABC-123",
  title: "Two parts",
  coverImage: null,
  versions: [version(1, "CD1"), version(2, "CD2")],
};
const single = {
  number: null,
  title: "Single",
  coverImage: null,
  versions: [version(3, null)],
};

const button = (el: HTMLElement, text: string) => {
  const found = Array.from(el.querySelectorAll("button")).find((b) =>
    (b.getAttribute("aria-label") ?? b.textContent)?.includes(text)
  );
  if (!found) throw new Error(`button not found: ${text}`);
  return found;
};
const click = async (target: HTMLElement) => {
  await act(async () => target.click());
  await flush();
};
const key = (el: HTMLElement, name: string) =>
  act(async () => {
    el.querySelector("[role=dialog]")!.dispatchEvent(
      new KeyboardEvent("keydown", { key: name, bubbles: true })
    );
  });
const pointer = (target: Element, type: string, x: number) =>
  act(async () => {
    target.dispatchEvent(
      new MouseEvent(type, {
        bubbles: true,
        button: 0,
        clientX: x,
        clientY: 50,
      })
    );
  });

async function open_wall() {
  const onClose = vi.fn();
  const onOpenFile = vi.fn();
  const view = await mount(
    h(PlayWall, {
      library: { ...default_library_filter_draft(), studio: "X" },
      onClose,
      onOpenFile,
    })
  );
  await flush();
  return { ...view, onClose, onOpenFile };
}

describe("PlayWall", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.getPlayWall.mockResolvedValue([two_parts, single]);
    api.preparePlayback.mockImplementation(
      async (id: number) => `/m/${id}.mp4`
    );
  });

  it("plays in place, continues with the next part and counts each once", async () => {
    const { el, unmount } = await open_wall();
    expect(api.getPlayWall.mock.calls[0][0].studio).toBe("X");
    await click(button(el, "播放 Two parts"));
    expect(api.preparePlayback).toHaveBeenLastCalledWith(1);
    let video = el.querySelector("video")!;
    const at = async (seconds: number, played = seconds) => {
      const values = {
        currentTime: seconds,
        duration: 600,
        played: { length: 1, start: () => seconds - played, end: () => seconds },
      };
      for (const [name, value] of Object.entries(values)) {
        Object.defineProperty(video, name, {
          value,
          writable: true,
          configurable: true,
        });
      }
      await act(async () => {
        video.dispatchEvent(new Event("timeupdate", { bubbles: true }));
      });
    };
    await at(5);
    await at(300, 5);
    expect(api.recordPlay, "jumping ahead is not watching").not.toHaveBeenCalled();
    await at(12);
    await at(13);
    expect(api.recordPlay.mock.calls).toEqual([[1]]);
    await act(async () => {
      video.dispatchEvent(new Event("ended", { bubbles: true }));
    });
    await flush();
    expect(api.preparePlayback).toHaveBeenLastCalledWith(2);
    expect(button(el, "CD2").getAttribute("aria-pressed")).toBe("true");
    video = el.querySelector("video")!;
    await at(600, 2);
    const end = () =>
      act(async () => {
        video.dispatchEvent(new Event("ended", { bubbles: true }));
      });
    await end();
    expect(api.recordPlay.mock.calls, "dragged to the end").toEqual([[1]]);
    await at(5);
    Object.defineProperty(video, "duration", { value: 5 });
    await end();
    expect(api.recordPlay.mock.calls).toEqual([[1], [2]]);
    // The replaced video had the focus; Escape must still work from the page
    await act(async () => {
      (document.activeElement as HTMLElement | null)?.blur();
      document.body.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true })
      );
    });
    expect(el.querySelector("video")).toBeNull();
    await unmount();
  });

  it("escape closes the player first, then the wall, and focus returns", async () => {
    const { el, onClose, unmount } = await open_wall();
    await key(el, "ArrowRight");
    expect(document.activeElement).toBe(button(el, "播放 Single"));
    await click(button(el, "播放 Single"));
    await key(el, "Escape");
    expect(el.querySelector("video")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(button(el, "播放 Single"));
    await key(el, "Escape");
    expect(onClose).toHaveBeenCalled();
    await unmount();
  });

  it("a drag does not open the cover under it, a click does", async () => {
    const { el, unmount } = await open_wall();
    const tile = button(el, "播放 Single");
    await pointer(tile, "pointerdown", 100);
    await pointer(tile, "pointermove", 160);
    await pointer(tile, "pointerup", 160);
    await click(tile);
    expect(api.preparePlayback).not.toHaveBeenCalled();
    await pointer(tile, "pointerdown", 100);
    await pointer(tile, "pointermove", 102);
    await pointer(tile, "pointerup", 102);
    await click(tile);
    expect(api.preparePlayback).toHaveBeenCalledWith(3);
    await unmount();
  });

  it("offers the default player when the format or file fails", async () => {
    const { el, onOpenFile, unmount } = await open_wall();
    await click(button(el, "播放 Single"));
    await act(async () => {
      el.querySelector("video")!.dispatchEvent(new Event("error"));
    });
    expect(el.querySelector("[role=alert]")?.textContent).toContain(
      "無法在程式內播放"
    );
    await click(button(el, "預設播放器"));
    expect(api.openWithDefaultPlayer).toHaveBeenCalledWith(3);
    await click(button(el, "詳細資料"));
    expect(onOpenFile).toHaveBeenCalledWith(3);
    await click(button(el, "關閉"));
    api.preparePlayback.mockRejectedValue(new Error("檔案路徑不存在"));
    await click(button(el, "播放 Two parts"));
    expect(el.querySelector("[role=alert]")?.textContent).toContain(
      "檔案路徑不存在"
    );
    await unmount();
  });

  it("leaves fullscreen when the wall goes away", async () => {
    const { el, unmount } = await open_wall();
    await click(button(el, "全螢幕"));
    expect(win.setFullscreen).toHaveBeenLastCalledWith(true);
    await unmount();
    expect(win.setFullscreen).toHaveBeenLastCalledWith(false);
  });
});
