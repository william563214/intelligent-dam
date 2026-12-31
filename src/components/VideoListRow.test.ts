import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata } from "../types";
import { flush, h, mount } from "../test/domRender";

vi.mock("../utils/spritePreview", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../utils/spritePreview")>();
  return {
    ...actual,
    path_to_asset_url: async (path: string) => path,
  };
});

function sample_item(
  overrides: Partial<FileWithMetadata> = {},
  file_overrides: Partial<FileWithMetadata["file"]> = {}
): FileWithMetadata {
  return {
    file: {
      id: 21,
      path: "D:/library/deep/nested/sample-clip.mp4",
      size: 4096,
      created_at: "2024-01-01",
      phash: null,
      status: "scrape_failed",
      duration: 125,
      width: 1920,
      height: 1080,
      ...file_overrides,
    },
    metadata: {
      file_id: 21,
      title: "List Clip",
      studio: "StudioY",
      release_date: null,
      summary: null,
      cover_image: "D:/covers/list.jpg",
      sprite_sheet_path: null,
      source_type: null,
    },
    tags: [
      { id: 1, name: "Ada", category: "Actor" },
      { id: 2, name: "Bea", category: "Actor" },
      { id: 3, name: "Cara", category: "Actor" },
      { id: 4, name: "Dana", category: "Actor" },
      { id: 5, name: "Outdoor", category: "Tag" },
      { id: 6, name: "Night", category: "Tag" },
      { id: 7, name: "Rain", category: "Tag" },
      { id: 8, name: "Fog", category: "Tag" },
    ],
    metadataMergePending: true,
    scrapeChoicePending: false,
    organizedAt: "2024-03-01",
    ...overrides,
  };
}

describe("VideoListRow", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("shows thumb title path tags status media organized and pending marker", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, { fileWithMetadata: sample_item() })
    );
    await flush();

    expect(el.querySelector("[data-testid=video-list-row-thumb]")).toBeTruthy();
    expect(
      el.querySelector("[data-testid=video-list-row-title]")?.textContent
    ).toBe("List Clip");
    const path = el.querySelector(
      "[data-testid=video-list-row-path]"
    ) as HTMLElement;
    expect(path.getAttribute("title")).toBe(
      "D:/library/deep/nested/sample-clip.mp4"
    );
    expect(path.textContent).toContain("sample-clip.mp4");
    expect(el.querySelector("[data-testid=video-list-row-tags]")?.textContent).toContain(
      "Ada"
    );
    expect(el.querySelector("[data-testid=video-list-row-tags]")?.textContent).toContain(
      "Outdoor"
    );
    expect(
      el.querySelector("[data-testid=video-list-row-status]")?.textContent
    ).toContain("刮削失敗");
    expect(
      el.querySelector("[data-testid=video-list-row-media]")?.textContent
    ).toContain("2:05");
    expect(
      el.querySelector("[data-testid=video-list-row-media]")?.textContent
    ).toContain("1080p");
    expect(el.querySelector("[data-testid=video-list-row-pending]")).toBeTruthy();
    expect(
      el.querySelector("[data-testid=video-list-row-organized]")
    ).toBeTruthy();
    expect(
      el.querySelector("[data-testid=video-list-row-cover]")?.getAttribute(
        "loading"
      )
    ).toBe("lazy");
    expect(
      el.querySelector("[data-testid=video-list-row-cover]")?.getAttribute(
        "decoding"
      )
    ).toBe("async");
    await unmount();
  });

  it("shows pending marker for scrapeChoicePending on ready files", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(
          {
            metadataMergePending: false,
            scrapeChoicePending: true,
            organizedAt: null,
          },
          { status: "ready" }
        ),
      })
    );
    expect(el.querySelector("[data-testid=video-list-row-pending]")).toBeTruthy();
    expect(el.querySelector("[data-testid=video-list-row-organized]")).toBeNull();
    await unmount();
  });

  it("shows +N extra tags with title listing hidden names", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, { fileWithMetadata: sample_item() })
    );
    const extra = el.querySelector(
      "[data-testid=video-list-row-extra-tags]"
    ) as HTMLElement;
    expect(extra.textContent).toBe("+2");
    expect(extra.getAttribute("title")).toContain("Dana");
    expect(extra.getAttribute("title")).toContain("Fog");
    await unmount();
  });

  it("keeps checkbox as sibling of open region without nesting roles", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        onOpen: () => {},
      })
    );
    const open = el.querySelector(
      "[data-testid=video-list-row-open]"
    ) as HTMLElement;
    const checkbox = el.querySelector(
      "[data-testid=video-list-row-select]"
    ) as HTMLInputElement;
    expect(open.getAttribute("role")).toBe("button");
    expect(open.getAttribute("aria-label")).toBe("List Clip");
    expect(open.contains(checkbox)).toBe(false);
    await unmount();
  });

  it("omits open role and aria-label when onOpen is absent", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, { fileWithMetadata: sample_item() })
    );
    const open = el.querySelector(
      "[data-testid=video-list-row-open]"
    ) as HTMLElement;
    expect(open.getAttribute("role")).toBeNull();
    expect(open.getAttribute("aria-label")).toBeNull();
    await unmount();
  });

  it("highlights selected rows", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        selected: true,
      })
    );
    const row = el.querySelector(
      "[data-testid=video-list-row]"
    ) as HTMLElement;
    expect(row.getAttribute("data-selected")).toBe("true");
    expect(row.className).toContain("bg-blue-50");
    await unmount();
  });

  it("toggles selection without opening detail", async () => {
    const onToggleSelect = vi.fn();
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        selected: false,
        onToggleSelect,
        onOpen,
      })
    );
    const checkbox = el.querySelector(
      "[data-testid=video-list-row-select]"
    ) as HTMLInputElement;
    await act(async () => {
      checkbox.click();
    });
    expect(onToggleSelect).toHaveBeenCalledTimes(1);
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("opens detail on click and Enter or Space on the open region", async () => {
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        onOpen,
      })
    );
    const open = el.querySelector(
      "[data-testid=video-list-row-open]"
    ) as HTMLElement;
    await act(async () => {
      open.click();
    });
    await act(async () => {
      open.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true })
      );
    });
    await act(async () => {
      open.dispatchEvent(
        new KeyboardEvent("keydown", { key: " ", bubbles: true })
      );
    });
    expect(onOpen).toHaveBeenCalledTimes(3);
    await unmount();
  });

  it("does not open detail when Space is pressed on the checkbox", async () => {
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        onOpen,
        onToggleSelect: () => {},
      })
    );
    const checkbox = el.querySelector(
      "[data-testid=video-list-row-select]"
    ) as HTMLInputElement;
    await act(async () => {
      checkbox.dispatchEvent(
        new KeyboardEvent("keydown", { key: " ", bubbles: true })
      );
    });
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("falls back to placeholder when cover image errors", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, { fileWithMetadata: sample_item() })
    );
    await flush();
    const img = el.querySelector(
      "[data-testid=video-list-row-cover]"
    ) as HTMLImageElement;
    await act(async () => {
      img.dispatchEvent(new Event("error"));
    });
    await flush();
    expect(
      el.querySelector("[data-testid=video-list-row-placeholder]")
    ).toBeTruthy();
    expect(el.querySelector("[data-testid=video-list-row-cover]")).toBeNull();
    await unmount();
  });

  it("exposes suspected duplicate resolve actions", async () => {
    const onResolveSuspected = vi.fn(async () => {});
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(
          {
            suspectedDuplicate: {
              keeperId: 9,
              keeperPath: "D:/keep/keeper.mp4",
              distance: 2,
            },
          },
          { status: "suspected_duplicate" }
        ),
        onOpen,
        onResolveSuspected,
      })
    );
    expect(
      el.querySelector("[data-testid=video-list-row-suspected]")
    ).toBeTruthy();
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=video-list-row-confirm-duplicate]"
        ) as HTMLButtonElement
      ).click();
    });
    expect(onResolveSuspected).toHaveBeenCalledWith(21, "confirm");
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("exposes path collision resolve actions", async () => {
    const onResolvePathCollision = vi.fn(async () => {});
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(
          {
            pathCollision: {
              desiredPath: "D:/out/clip.mp4",
              occupantFileId: 8,
            },
          },
          { status: "path_collision" }
        ),
        onOpen,
        onResolvePathCollision,
      })
    );
    expect(
      el.querySelector("[data-testid=video-list-row-collision]")
    ).toBeTruthy();
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=video-list-row-collision-suffix]"
        ) as HTMLButtonElement
      ).click();
    });
    expect(onResolvePathCollision).toHaveBeenCalledWith(
      21,
      "suffix",
      "D:/out/clip.mp4"
    );
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("keeps the decision buttons after an offline drive changed the status", async () => {
    const { default: VideoListRow } = await import("./VideoListRow");
    const buttons = async (status: string) => {
      const { el, unmount } = await mount(
        h(VideoListRow, {
          fileWithMetadata: sample_item(
            {
              suspectedDuplicate: { keeperId: 3, keeperPath: "D:/a.mp4", distance: 0 },
              pathCollision: { desiredPath: "D:/b.mp4", occupantFileId: null },
            },
            { status }
          ),
          onResolveSuspected: vi.fn(async () => undefined),
          onResolvePathCollision: vi.fn(async () => undefined),
        })
      );
      const names = Array.from(el.querySelectorAll("button")).map((b) => b.textContent);
      await unmount();
      return names.filter((n) => /確認重複|忽略|加後綴|跳過|覆蓋/.test(n || ""));
    };
    expect(await buttons("ready")).toEqual(["忽略", "加後綴", "跳過", "覆蓋"]);
    expect(await buttons("missing")).toEqual([]);
  });
});
