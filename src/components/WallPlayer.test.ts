import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({
  chooseSubtitle: vi.fn(),
  downloadOnlineSubtitle: vi.fn(),
  findOnlineSubtitles: vi.fn(),
  listSubtitles: vi.fn(),
  loadSubtitle: vi.fn(),
  openWithDefaultPlayer: vi.fn(async () => {}),
  preparePlayback: vi.fn(async (id: number) => `/m/${id}.mp4`),
  recordPlay: vi.fn(async () => {}),
}));
vi.mock("../api", () => api);

import WallPlayer from "./WallPlayer";

const version = (fileId: number, part: string) => ({
  fileId,
  fileName: `${fileId}.mp4`,
  part,
  width: 1920,
  height: 1080,
});
const item = {
  number: "ABC-123",
  title: "Two parts",
  coverImage: null,
  versions: [version(1, "CD1"), version(2, "CD2")],
};

const button = (el: HTMLElement, text: string) => {
  const found = Array.from(el.querySelectorAll("button")).find((b) =>
    b.textContent?.includes(text)
  );
  if (!found) throw new Error(`button not found: ${text}`);
  return found;
};
const click = async (target: HTMLElement) => {
  await act(async () => target.click());
  await flush();
};
const pick = async (el: HTMLElement, label: string, value: string) => {
  const field = Array.from(el.querySelectorAll("label")).find((l) =>
    l.textContent?.startsWith(label)
  );
  const select = field!.querySelector("select")!;
  await act(async () => {
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await flush();
};
const track_label = (el: HTMLElement) =>
  el.querySelector("track")?.getAttribute("label") ?? null;

async function open_player() {
  const view = await mount(
    h(WallPlayer, {
      item,
      box: { left: 0, top: 0, width: 640 },
      onClose: vi.fn(),
      onOpenFile: vi.fn(),
    })
  );
  await flush();
  return view;
}

describe("WallPlayer subtitles", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    api.listSubtitles.mockImplementation(async (id: number) => [
      `${id}.srt`,
      `${id}.zh.ass`,
    ]);
    api.loadSubtitle.mockImplementation(async (_id: number, name: string) => ({
      name,
      vtt: "WEBVTT\n\n",
    }));
  });

  it("loads the matching file for each part and stays off once turned off", async () => {
    const { el, unmount } = await open_player();
    expect(track_label(el)).toBe("1.srt");
    await click(button(el, "CD2"));
    expect(api.loadSubtitle).toHaveBeenLastCalledWith(2, "2.srt");
    expect(track_label(el)).toBe("2.srt");
    await click(button(el, "字幕"));
    await pick(el, "字幕檔", "");
    expect(track_label(el)).toBeNull();
    api.loadSubtitle.mockClear();
    await click(button(el, "CD1"));
    expect(api.loadSubtitle).not.toHaveBeenCalled();
    await unmount();
    // Remembered for the next video as well
    const again = await open_player();
    expect(track_label(again.el)).toBeNull();
    await click(button(again.el, "字幕"));
    await pick(again.el, "字幕檔", "1.zh.ass");
    expect(track_label(again.el)).toBe("1.zh.ass");
    await again.unmount();
  });

  it("applies and remembers the look", async () => {
    const { el, unmount } = await open_player();
    await click(button(el, "字幕"));
    await pick(el, "顏色", "yellow");
    expect(el.querySelector("style")?.textContent).toContain("#ffe45c");
    await unmount();
    const again = await open_player();
    expect(again.el.querySelector("style")?.textContent).toContain("#ffe45c");
    await again.unmount();
  });

  it("takes a file chosen by hand; cancelling changes nothing", async () => {
    api.listSubtitles.mockResolvedValue([]);
    const { el, unmount } = await open_player();
    await click(button(el, "字幕"));
    api.chooseSubtitle.mockResolvedValueOnce(null);
    await click(button(el, "選擇其他字幕檔"));
    expect(track_label(el)).toBeNull();
    api.chooseSubtitle.mockResolvedValueOnce({ name: "x.ass", vtt: "WEBVTT" });
    await click(button(el, "選擇其他字幕檔"));
    expect(api.chooseSubtitle).toHaveBeenLastCalledWith(1);
    expect(track_label(el)).toBe("x.ass");
    await unmount();
  });

  it("saves an online subtitle next to the video and shows it", async () => {
    api.listSubtitles.mockResolvedValue([]);
    const { el, unmount } = await open_player();
    await click(button(el, "字幕"));
    api.findOnlineSubtitles.mockRejectedValueOnce("線上找字幕目前關閉");
    await click(button(el, "線上找字幕"));
    expect(el.querySelector("[role=alert]")?.textContent).toBe(
      "線上找字幕目前關閉"
    );
    expect(el.textContent).not.toContain("讀取失敗");

    api.findOnlineSubtitles.mockResolvedValueOnce([
      { title: "ABC-123", original: "Japanese", page: "subs/7/ABC-123.html" },
    ]);
    await click(button(el, "線上找字幕"));
    expect(el.querySelector("[role=alert]")).toBeNull();
    expect(el.textContent).toContain("可能為機器翻譯");
    api.downloadOnlineSubtitle.mockResolvedValueOnce("1.zh-TW.srt");
    await click(button(el, "譯自 Japanese"));
    expect(api.downloadOnlineSubtitle).toHaveBeenLastCalledWith(
      1,
      "subs/7/ABC-123.html"
    );
    expect(track_label(el)).toBe("1.zh-TW.srt");
    // Listed from now on, so it can be turned off and on again
    await pick(el, "字幕檔", "");
    await pick(el, "字幕檔", "1.zh-TW.srt");
    expect(track_label(el)).toBe("1.zh-TW.srt");
    await unmount();
  });

  it("does not show an online subtitle on another part", async () => {
    const { el, unmount } = await open_player();
    await click(button(el, "字幕"));
    api.findOnlineSubtitles.mockResolvedValueOnce([
      { title: "ABC-123", original: null, page: "subs/7/ABC-123.html" },
    ]);
    await click(button(el, "線上找字幕"));
    let finish: (name: string) => void = () => {};
    api.downloadOnlineSubtitle.mockImplementationOnce(
      () => new Promise((resolve) => (finish = resolve))
    );
    const panel = el.querySelector("#subtitle-panel") as HTMLElement;
    await click(button(panel, "ABC-123"));
    await click(button(el, "CD2"));
    expect(el.textContent).not.toContain("可能為機器翻譯");
    await act(async () => finish("1.zh-TW.srt"));
    await flush();
    expect(track_label(el)).toBe("2.srt");
    expect(el.textContent).not.toContain("1.zh-TW.srt");
    await unmount();
  });

  it("keeps playing when the subtitles cannot be read", async () => {
    api.loadSubtitle.mockRejectedValue(new Error("壞掉的字幕檔"));
    const { el, unmount } = await open_player();
    expect(el.querySelector("video")).not.toBeNull();
    await click(button(el, "字幕（讀取失敗）"));
    expect(el.querySelector("[role=alert]")?.textContent).toBe("壞掉的字幕檔");
    await unmount();
  });

  it("ignores subtitles that arrive after switching parts", async () => {
    let finish: (value: unknown) => void = () => {};
    api.loadSubtitle.mockImplementationOnce(
      () => new Promise((resolve) => (finish = resolve))
    );
    const { el, unmount } = await open_player();
    await click(button(el, "CD2"));
    expect(track_label(el)).toBe("2.srt");
    await act(async () => finish({ name: "1.srt", vtt: "WEBVTT" }));
    await flush();
    expect(track_label(el)).toBe("2.srt");
    await unmount();
  });
});
