import { act } from "react";
import { describe, expect, it, vi, beforeEach } from "vitest";
import type { FileWithMetadata } from "../types";
import { flush, h, mount } from "../test/domRender";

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

async function open_tags_popover(el: HTMLElement) {
  const toggle = el.querySelector(
    "[data-testid=video-card-tags-toggle]"
  ) as HTMLButtonElement;
  await act(async () => {
    toggle.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  await flush();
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

  it("shows first two actors and keeps other tags in a popover", async () => {
    const onOpen = vi.fn();
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, { fileWithMetadata: sample_item(), onOpen })
    );
    const actors = Array.from(
      el.querySelectorAll("[data-testid=video-card-actor]")
    ).map((node) => node.textContent);
    expect(actors).toEqual(["Ada", "Bea"]);
    const extra = el.querySelector(
      "[data-testid=video-card-extra-actors]"
    ) as HTMLElement;
    expect(extra?.textContent).toBe("+1");
    expect(extra?.getAttribute("title")).toBe("Cara");
    expect(el.querySelector("[data-testid=video-card-tags-popover]")).toBeNull();

    await open_tags_popover(el);
    expect(el.querySelector("[data-testid=video-card-tags-popover]")?.textContent).toContain(
      "Outdoor"
    );
    expect(el.querySelector("[data-testid=video-card-tags-popover]")?.textContent).toContain(
      "Night"
    );
    expect(onOpen).not.toHaveBeenCalled();
    await unmount();
  });

  it("does not clip the tags popover with card overflow", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const many_tags = Array.from({ length: 12 }, (_, index) => ({
      id: 100 + index,
      name: `Tag-${index + 1}`,
      category: "Tag",
    }));
    const { el, unmount } = await mount(
      h(VideoCard, {
        fileWithMetadata: sample_item({ tags: many_tags }),
      })
    );
    const card = el.querySelector("[data-testid=video-card]") as HTMLElement;
    const media = el.querySelector("[data-testid=video-card-media]") as HTMLElement;
    expect(card.className).not.toContain("overflow-hidden");
    expect(media.className).toContain("overflow-hidden");
    expect(media.className).toContain("rounded-t-lg");

    await open_tags_popover(el);
    const popover = el.querySelector(
      "[data-testid=video-card-tags-popover]"
    ) as HTMLElement;
    expect(popover).toBeTruthy();
    expect(popover.textContent).toContain("Tag-12");
    let ancestor: HTMLElement | null = popover;
    while (ancestor && ancestor !== card) {
      expect(getComputedStyle(ancestor).overflow).not.toBe("hidden");
      ancestor = ancestor.parentElement;
    }
    await unmount();
  });

  it("closes tags popover on Escape and outside click", async () => {
    const { default: VideoCard } = await import("./VideoCard");
    const { el, unmount } = await mount(
      h(VideoCard, { fileWithMetadata: sample_item() })
    );
    await open_tags_popover(el);
    expect(el.querySelector("[data-testid=video-card-tags-popover]")).toBeTruthy();

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(el.querySelector("[data-testid=video-card-tags-popover]")).toBeNull();

    await open_tags_popover(el);
    expect(el.querySelector("[data-testid=video-card-tags-popover]")).toBeTruthy();
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    await flush();
    expect(el.querySelector("[data-testid=video-card-tags-popover]")).toBeNull();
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
});
