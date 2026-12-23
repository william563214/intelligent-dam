import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const getDuplicateReport = vi.fn();
const reclaimDuplicate = vi.fn(async (..._args: unknown[]) => undefined);

vi.mock("../api", () => ({
  getDuplicateReport: () => getDuplicateReport(),
  reclaimDuplicate: (...args: unknown[]) => reclaimDuplicate(...args),
  reclaimLeftover: vi.fn(),
  resolveSuspectedDuplicate: vi.fn(),
}));

function side(id: number, path: string, size: number | null) {
  return {
    file: { id, path, size: size ?? 0, status: "ready", play_count: 0 },
    title: null,
    coverImage: null,
    tagCount: 0,
    disk: size === null ? null : { size, mtime: 7 },
  };
}

function buttons(el: HTMLElement, text: string) {
  return Array.from(el.querySelectorAll("button")).filter((node) =>
    node.textContent?.includes(text)
  );
}

describe("DuplicatesPage", () => {
  afterEach(() => vi.restoreAllMocks());

  it("shows full paths before recycling and sends the state the user saw", async () => {
    getDuplicateReport.mockResolvedValue({
      pairs: [
        {
          distance: 2,
          keeper: side(1, "/v/keeper.mp4", 1024),
          suspect: side(2, "/v/suspect.mp4", 2048),
          recommendedKeepId: 2,
        },
      ],
      leftovers: [],
    });
    // As in the app, where the dialog plugin answers with a Promise
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    const { default: DuplicatesPage } = await import("./DuplicatesPage");
    const { el, unmount } = await mount(
      h(DuplicatesPage, { onOpenFile: () => undefined })
    );
    await flush();
    const keep_suspect = () => buttons(el, "保留這個")[1];
    await act(async () => keep_suspect().click());
    const text = String(confirm.mock.calls[0][0]);
    expect(text.indexOf("/v/keeper.mp4")).toBeLessThan(text.indexOf("/v/suspect.mp4"));
    expect(reclaimDuplicate).not.toHaveBeenCalled();

    answer = true;
    await act(async () => keep_suspect().click());
    await flush();
    expect(reclaimDuplicate).toHaveBeenCalledWith(
      2,
      { size: 2048, mtime: 7 },
      1,
      { size: 1024, mtime: 7 }
    );
    await unmount();
  });

  it("blocks recycling when either file is gone", async () => {
    getDuplicateReport.mockResolvedValue({
      pairs: [
        {
          distance: 0,
          keeper: side(1, "/v/keeper.mp4", null),
          suspect: side(2, "/v/suspect.mp4", 2048),
          recommendedKeepId: 2,
        },
      ],
      leftovers: [],
    });
    const { default: DuplicatesPage } = await import("./DuplicatesPage");
    const { el, unmount } = await mount(
      h(DuplicatesPage, { onOpenFile: () => undefined })
    );
    await flush();
    expect(buttons(el, "保留這個").every((b) => b.disabled)).toBe(true);
    await unmount();
  });
});
