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

  it("shows cover title media and pending marker", async () => {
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
      el.querySelector("[data-testid=video-wall-tile-title]")?.textContent
    ).toBe("Wall Clip");
    expect(
      el.querySelector("[data-testid=video-wall-tile-media]")?.textContent
    ).toContain("1:01:01");
    expect(
      el.querySelector("[data-testid=video-wall-tile-media]")?.textContent
    ).toContain("4K");
    expect(el.querySelector("[data-testid=video-wall-tile-pending]")).toBeTruthy();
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

  it("opens detail when the tile is clicked", async () => {
    const onOpen = vi.fn();
    const { default: VideoWallTile } = await import("./VideoWallTile");
    const { el, unmount } = await mount(
      h(VideoWallTile, {
        fileWithMetadata: sample_item(),
        onOpen,
      })
    );
    const tile = el.querySelector(
      "[data-testid=video-wall-tile]"
    ) as HTMLElement;
    await act(async () => {
      tile.click();
    });
    expect(onOpen).toHaveBeenCalledTimes(1);
    await unmount();
  });
});
