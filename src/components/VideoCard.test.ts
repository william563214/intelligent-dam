import { act } from "react";
import { describe, expect, it, vi, beforeEach } from "vitest";
import type { FileWithMetadata } from "../types";
import { h, mount } from "../test/domRender";

vi.mock("../utils/spritePreview", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../utils/spritePreview")>();
  return {
    ...actual,
    path_to_asset_url: async (path: string) => path,
    load_sprite_preview: async () => null,
  };
});

function sample_item(
  overrides: Partial<FileWithMetadata> = {},
  file_overrides: Partial<FileWithMetadata["file"]> = {}
): FileWithMetadata {
  return {
    file: {
      id: 11,
      path: "C:/videos/sample.mp4",
      size: 2048,
      created_at: "2024-01-01",
      phash: null,
      status: "ready",
      duration: 754,
      width: 1280,
      height: 720,
      ...file_overrides,
    },
    metadata: {
      file_id: 11,
      title: "Sample Clip",
      studio: "StudioX",
      release_date: "2024-02-01",
      summary: null,
      cover_image: null,
      sprite_sheet_path: null,
      source_type: null,
    },
    tags: [
      { id: 1, name: "Ada", category: "Actor" },
      { id: 2, name: "Bea", category: "Actor" },
      { id: 3, name: "Cara", category: "Actor" },
      { id: 4, name: "Outdoor", category: "Tag" },
      { id: 5, name: "Night", category: "Tag" },
    ],
    sourceIds: [],
    organizedAt: "2024-03-01",
    metadataMergePending: false,
    ...overrides,
  };
}

describe("VideoCard", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("shows duration and resolution when media info exists", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, { fileWithMetadata: sample_item() })
    );
    expect(el.querySelector("[data-testid=video-card-duration]")?.textContent).toBe(
      "12:34"
    );
    expect(
      el.querySelector("[data-testid=video-card-resolution]")?.textContent
    ).toBe("720p");
    await unmount();
  });

  it("hides duration and resolution placeholders when media info is missing", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item(
          {},
          { duration: null, width: null, height: null }
        ),
      })
    );
    expect(el.querySelector("[data-testid=video-card-duration]")).toBeNull();
    expect(el.querySelector("[data-testid=video-card-resolution]")).toBeNull();
    expect(el.textContent).not.toContain("undefined");
    expect(el.textContent).not.toContain("NaN");
    await unmount();
  });

  it("hides zero duration instead of showing 0:00", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({}, { duration: 0 }),
      })
    );
    expect(el.querySelector("[data-testid=video-card-duration]")).toBeNull();
    await unmount();
  });

  it("hides status badge for ready and shows it bottom-left for non-ready", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const ready = await mount(
      h(VideoCard, { fileWithMetadata: sample_item() })
    );
    expect(ready.el.querySelector("[data-testid=video-card-status]")).toBeNull();
    await ready.unmount();

    const failed = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({}, { status: "scrape_failed" }),
      })
    );
    const badge = failed.el.querySelector(
      "[data-testid=video-card-status]"
    ) as HTMLElement;
    expect(badge?.textContent).toContain("刮削失敗");
    expect(badge.className).toContain("left-2");
    expect(badge.className).toContain("bottom-2");
    expect(badge.className).not.toContain("top-2");
    await failed.unmount();
  });

  it("shows organized check and pending marker", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const organized = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({
          organizedAt: "2024-03-01",
          metadataMergePending: true,
        }),
      })
    );
    expect(
      organized.el.querySelector("[data-testid=video-card-organized]")
    ).toBeTruthy();
    expect(
      organized.el.querySelector("[data-testid=video-card-pending]")
    ).toBeTruthy();
    await organized.unmount();

    const choice = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({
          organizedAt: null,
          metadataMergePending: false,
          scrapeChoicePending: true,
        }),
      })
    );
    expect(choice.el.querySelector("[data-testid=video-card-status]")).toBeNull();
    expect(
      choice.el.querySelector("[data-testid=video-card-pending]")
    ).toBeTruthy();
    await choice.unmount();

    const clean = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({
          organizedAt: null,
          metadataMergePending: false,
          scrapeChoicePending: false,
        }),
      })
    );
    expect(clean.el.querySelector("[data-testid=video-card-organized]")).toBeNull();
    expect(clean.el.querySelector("[data-testid=video-card-pending]")).toBeNull();
    await clean.unmount();
  });

  it("shows only title, studio and year under the cover", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, { fileWithMetadata: sample_item() })
    );
    expect(el.textContent).toContain("Sample Clip");
    expect(el.textContent).toContain("StudioX · 2024");
    expect(el.textContent).not.toContain("Ada");
    expect(el.textContent).not.toContain("KB");
    await unmount();
  });

  it("opens detail on card click but not on action buttons", async () => {
    const onOpen = vi.fn();
    const onResolveSuspected = vi.fn(async () => undefined);
    const onResolvePathCollision = vi.fn(async () => undefined);
    const { default: VideoCard } = await import("./VideoCard");

    const open_mount = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item(),
        onOpen,
      })
    );
    await act(async () => {
      open_mount.el
        .querySelector("[data-testid=video-card]")
        ?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onOpen).toHaveBeenCalledTimes(1);
    await open_mount.unmount();

    onOpen.mockClear();
    const suspected = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item(
          {
            suspectedDuplicate: {
              keeperId: 2,
              keeperPath: "C:/videos/keeper.mp4",
              distance: 2,
            },
          },
          { status: "suspected_duplicate" }
        ),
        onOpen,
        onResolveSuspected,
      })
    );
    const confirm = Array.from(suspected.el.querySelectorAll("button")).find((b) =>
      (b.textContent || "").includes("確認重複")
    );
    expect(confirm).toBeTruthy();
    await act(async () => {
      confirm!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onResolveSuspected).toHaveBeenCalledWith(11, "confirm");
    expect(onOpen).not.toHaveBeenCalled();
    await suspected.unmount();

    onOpen.mockClear();
    const collision = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item(
          {
            pathCollision: {
              desiredPath: "C:/out/sample.mp4",
              occupantFileId: 9,
            },
          },
          { status: "path_collision" }
        ),
        onOpen,
        onResolvePathCollision,
      })
    );
    const suffix = Array.from(collision.el.querySelectorAll("button")).find((b) =>
      (b.textContent || "").includes("加後綴")
    );
    expect(suffix).toBeTruthy();
    await act(async () => {
      suffix!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onResolvePathCollision).toHaveBeenCalledWith(
      11,
      "suffix",
      "C:/out/sample.mp4"
    );
    expect(onOpen).not.toHaveBeenCalled();
    await collision.unmount();
  });

  it("keeps the decision buttons after an offline drive changed the status", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const buttons = async (status: string) => {
      const { el, unmount } = await mount(
        h(VideoCard, {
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
