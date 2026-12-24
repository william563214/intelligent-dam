import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({
  addWantedNumber: vi.fn(),
  checkFollows: vi.fn(),
  followFeed: vi.fn(),
  listFollows: vi.fn(),
  listReleases: vi.fn(),
  setReleaseStatus: vi.fn(),
  unfollow: vi.fn(),
}));
vi.mock("../api", () => api);

import ReleasesPage from "./ReleasesPage";

const release = {
  id: 5,
  number: "ABC-123",
  title: "Title",
  studio: "StudioX",
  releaseDate: "2026-12-01",
  followed: ["Ada"],
  links: [
    { name: "StashDB", url: "https://stashdb.org/scenes/x" },
    { name: "a.test", url: "https://a.test/x" },
  ],
  ownedFileId: null as number | null,
};
const follow = {
  id: 1,
  kind: "actor",
  source: "stashdb",
  name: "Ada",
  remoteId: "r",
  remoteName: "Ada",
  lastCheckedAt: "2026-12-22 00:00:00",
  lastError: null as string | null,
};

async function click(el: HTMLElement, text: string) {
  const button = Array.from(el.querySelectorAll("button")).find(
    (b) => (b.getAttribute("aria-label") ?? b.textContent) === text
  );
  if (!button) throw new Error(`button not found: ${text}`);
  await act(async () => button.click());
  await flush();
}

describe("ReleasesPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.listReleases.mockResolvedValue([release]);
    api.listFollows.mockResolvedValue([follow]);
  });

  it("marks a release as wanted or ignored", async () => {
    const { el, unmount } = await mount(
      h(ReleasesPage, { onOpenFile: vi.fn() })
    );
    await flush();
    expect(el.textContent).toContain("追蹤：Ada");
    await click(el, "想要 ABC-123");
    expect(api.setReleaseStatus).toHaveBeenLastCalledWith([5], "wanted");
    await click(el, "略過 ABC-123");
    expect(api.setReleaseStatus).toHaveBeenLastCalledWith([5], "ignored");
    await unmount();
  });

  it("opens the library file of an owned wanted release", async () => {
    api.listReleases.mockResolvedValue([{ ...release, ownedFileId: 9 }]);
    const onOpenFile = vi.fn();
    const { el, unmount } = await mount(h(ReleasesPage, { onOpenFile }));
    await flush();
    await click(el, "想要");
    expect(api.listReleases).toHaveBeenLastCalledWith("wanted");
    await click(el, "已入庫，開啟 ABC-123");
    expect(onOpenFile).toHaveBeenCalledWith(9);
    await unmount();
  });

  it("links to every source and follows a feed address", async () => {
    const feed = {
      ...follow,
      id: 2,
      kind: "studio",
      source: "feed",
      name: "Site",
      remoteName: "Site",
      remoteId: "https://a.test/rss",
    };
    api.followFeed.mockResolvedValue(feed);
    const { el, unmount } = await mount(
      h(ReleasesPage, { onOpenFile: vi.fn() })
    );
    await flush();
    const links = Array.from(el.querySelectorAll("a")).map((a) => a.href);
    expect(links).toEqual(release.links.map((l) => l.url));

    await click(el, "追蹤中");
    const field = el.querySelector("input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(
        Object.getPrototypeOf(field),
        "value"
      )!.set!.call(field, feed.remoteId);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
    api.listFollows.mockResolvedValue([follow, feed]);
    await click(el, "加入網址");
    expect(api.followFeed).toHaveBeenCalledWith("https://a.test/rss");
    expect(field.value).toBe("");
    expect(el.textContent).toContain("已加入「Site」");
    expect(el.textContent).toContain("https://a.test/rss");
    expect(el.textContent).not.toContain("SiteRSS・StashDB");
    await unmount();
  });

  it("reports check results and the reason a follow failed", async () => {
    api.checkFollows.mockResolvedValue({ checked: 0, failed: 1, added: 0 });
    api.listFollows.mockResolvedValue([{ ...follow, lastError: "連線逾時" }]);
    const { el, unmount } = await mount(
      h(ReleasesPage, { onOpenFile: vi.fn() })
    );
    await flush();
    await click(el, "立即檢查");
    expect(el.textContent).toContain("1 個失敗");
    await click(el, "追蹤中");
    expect(el.textContent).toContain("連線逾時");
    await unmount();
  });
});
