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
      { id: 2, name: "Outdoor", category: "Tag" },
    ],
    metadataMergePending: true,
    scrapeChoicePending: false,
    ...overrides,
  };
}

describe("VideoListRow", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("shows thumb title path tags status media and pending marker", async () => {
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

  it("opens detail when the row is clicked", async () => {
    const onOpen = vi.fn();
    const { default: VideoListRow } = await import("./VideoListRow");
    const { el, unmount } = await mount(
      h(VideoListRow, {
        fileWithMetadata: sample_item(),
        onOpen,
      })
    );
    const row = el.querySelector(
      "[data-testid=video-list-row]"
    ) as HTMLElement;
    await act(async () => {
      row.click();
    });
    expect(onOpen).toHaveBeenCalledTimes(1);
    await unmount();
  });
});
