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
      id: 31,
      path: "E:/wall/clip.mp4",
      size: 1024,
      created_at: "2024-01-01",
      phash: null,
      status: "processing",
      duration: 3661,
      width: 3840,
      height: 2160,
      ...file_overrides,
    },
    metadata: {
      file_id: 31,
      title: "Wall Clip",
      studio: null,
      release_date: null,
      summary: null,
      cover_image: "E:/covers/wall.jpg",
      sprite_sheet_path: null,
      source_type: null,
    },
    tags: [],
    scrapeChoicePending: true,
    ...overrides,
  };
}

describe("VideoWallTile", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("shows cover title media status and pending marker", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, { fileWithMetadata: sample_item() })
    );
    await flush();

    expect(
      (el.querySelector("[data-testid=video-wall-tile-cover]") as HTMLImageElement)
        ?.src
    ).toContain("wall.jpg");
    expect(
      el.querySelector("[data-testid=video-wall-tile-cover]")?.getAttribute(
        "loading"
      )
    ).toBe("lazy");
    expect(
      el.querySelector("[data-testid=video-wall-tile-cover]")?.getAttribute(
        "decoding"
      )
    ).toBe("async");
    expect(
      el.querySelector("[data-testid=video-wall-tile-title]")?.textContent
    ).toBe("Wall Clip");
    expect(
      el.querySelector("[data-testid=video-wall-tile-media]")?.textContent
    ).toContain("1:01:01");
    expect(
      el.querySelector("[data-testid=video-wall-tile-media]")?.textContent
    ).toContain("4K");
    expect(
      el.querySelector("[data-testid=video-wall-tile-status]")?.textContent
    ).toContain("處理中");
    expect(el.querySelector("[data-testid=video-wall-tile-pending]")).toBeTruthy();
    await unmount();
  });

  it("shows pending marker for metadataMergePending on ready files", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(
          {
            scrapeChoicePending: false,
            metadataMergePending: true,
          },
          { status: "ready" }
        ),
      })
    );
    expect(el.querySelector("[data-testid=video-wall-tile-pending]")).toBeTruthy();
    expect(el.querySelector("[data-testid=video-wall-tile-status]")).toBeNull();
    await unmount();
  });

  it("shows placeholder when cover is missing", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item({
          metadata: {
            file_id: 31,
            title: "No Cover",
            studio: null,
            release_date: null,
            summary: null,
            cover_image: null,
            sprite_sheet_path: null,
            source_type: null,
          },
        }),
      })
    );
    expect(
      el.querySelector("[data-testid=video-wall-tile-placeholder]")
    ).toBeTruthy();
    await unmount();
  });

  it("keeps checkbox as sibling of open region without nesting roles", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        onOpen: () => {},
      })
    );
    const open = el.querySelector(
      "[data-testid=video-wall-tile-open]"
    ) as HTMLElement;
    const checkbox = el.querySelector(
      "[data-testid=video-wall-tile-select]"
    ) as HTMLInputElement;
    expect(open.getAttribute("role")).toBe("button");
    expect(open.getAttribute("aria-label")).toBe("Wall Clip");
    expect(open.contains(checkbox)).toBe(false);
    await unmount();
  });

  it("rings selected tiles", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        selected: true,
      })
    );
    const tile = el.querySelector(
      "[data-testid=video-wall-tile]"
    ) as HTMLElement;
    expect(tile.getAttribute("data-selected")).toBe("true");
    expect(tile.className).toContain("ring-2");
    expect(tile.className).toContain("ring-blue-500");
    await unmount();
  });

  it("toggles selection without opening detail", async () => {
    const onToggleSelect = vi.fn();
    const onOpen = vi.fn();
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        selected: false,
        onToggleSelect,
        onOpen,
      })
    );
    const checkbox = el.querySelector(
      "[data-testid=video-wall-tile-select]"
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
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        onOpen,
      })
    );
    const open = el.querySelector(
      "[data-testid=video-wall-tile-open]"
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
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        onOpen,
        onToggleSelect: () => {},
      })
    );
    const checkbox = el.querySelector(
      "[data-testid=video-wall-tile-select]"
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
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, { fileWithMetadata: sample_item() })
    );
    await flush();
    const img = el.querySelector(
      "[data-testid=video-wall-tile-cover]"
    ) as HTMLImageElement;
    await act(async () => {
      img.dispatchEvent(new Event("error"));
    });
    await flush();
    expect(
      el.querySelector("[data-testid=video-wall-tile-placeholder]")
    ).toBeTruthy();
    expect(el.querySelector("[data-testid=video-wall-tile-cover]")).toBeNull();
    await unmount();
  });

  it("exposes suspected duplicate resolve actions", async () => {
    const onResolveSuspected = vi.fn(async () => {});
    const onOpen = vi.fn();
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(
          {
            scrapeChoicePending: false,
            suspectedDuplicate: {
              keeperId: 4,
              keeperPath: "E:/keep/a.mp4",
              distance: 1,
            },
          },
          { status: "suspected_duplicate" }
        ),
        onOpen,
        onResolveSuspected,
      })
    );
    expect(
      el.querySelector("[data-testid=video-wall-tile-suspected]")
    ).toBeTruthy();
    expect(
      el.querySelector("[data-testid=video-wall-tile-status]")?.textContent
    ).toContain("疑似重複");
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=video-wall-tile-ignore-duplicate]"
        ) as HTMLButtonElement
      ).click();
    });
    expect(onResolveSuspected).toHaveBeenCalledWith(31, "ignore");
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("exposes path collision resolve actions", async () => {
    const onResolvePathCollision = vi.fn(async () => {});
    const onOpen = vi.fn();
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(
          {
            scrapeChoicePending: false,
            pathCollision: {
              desiredPath: "E:/out/clip.mp4",
              occupantFileId: 2,
            },
          },
          { status: "path_collision" }
        ),
        onOpen,
        onResolvePathCollision,
      })
    );
    expect(
      el.querySelector("[data-testid=video-wall-tile-collision]")
    ).toBeTruthy();
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=video-wall-tile-collision-overwrite]"
        ) as HTMLButtonElement
      ).click();
    });
    expect(onResolvePathCollision).toHaveBeenCalledWith(
      31,
      "overwrite",
      "E:/out/clip.mp4"
    );
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("keeps the decision buttons after an offline drive changed the status", async () => {
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const buttons = async (status: string, pending: Partial<FileWithMetadata>) => {
      const { el, unmount } = await mount(
        h(VideoWallTile, {
          fileWithMetadata: sample_item(pending, { status }),
          onResolveSuspected: vi.fn(async () => undefined),
          onResolvePathCollision: vi.fn(async () => undefined),
        })
      );
      const names = Array.from(el.querySelectorAll("button")).map((b) => b.textContent);
      await unmount();
      return names;
    };
    const suspectedDuplicate = { keeperId: 3, keeperPath: "D:/a.mp4", distance: 0 };
    const pathCollision = { desiredPath: "D:/b.mp4", occupantFileId: null };
    expect(await buttons("ready", { suspectedDuplicate })).toEqual(["忽略"]);
    expect(await buttons("ready", { pathCollision })).toEqual(["加後綴", "跳過", "覆蓋"]);
    expect(await buttons("ready", { suspectedDuplicate, pathCollision })).toEqual(["忽略"]);
    expect(await buttons("missing", { suspectedDuplicate, pathCollision })).toEqual([]);
  });
});
