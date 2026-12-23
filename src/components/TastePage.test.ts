import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({ getTasteProfile: vi.fn() }));
vi.mock("../api", () => api);
vi.mock("./VideoCard", () => ({
  default: ({ onOpen }: { onOpen: () => void }) =>
    h("button", { onClick: onOpen }, "card"),
}));

import TastePage from "./TastePage";

const button = (el: HTMLElement, text: string) =>
  Array.from(el.querySelectorAll("button")).find((b) =>
    b.textContent?.includes(text)
  )!;

describe("TastePage", () => {
  it("says how many records are missing instead of guessing", async () => {
    api.getTasteProfile.mockResolvedValue({
      samples: 2,
      required: 5,
      names: [],
      picks: [],
    });
    const { el, unmount } = await mount(h(TastePage, { onOpenFile: vi.fn() }));
    await flush();
    expect(el.textContent).toContain("目前有 2 部");
    expect(el.textContent).not.toContain("偏好排行");
    await unmount();
  });

  it("shows evidence and reasons, and opens lists and files", async () => {
    api.getTasteProfile.mockResolvedValue({
      samples: 8,
      required: 5,
      names: [
        {
          kind: "actor",
          name: "Ada",
          played: 8,
          rated: 6,
          averageRating: 4.5,
          query: { tagIds: [3] },
        },
      ],
      picks: [
        {
          file: { file: { id: 9 } },
          reasons: [{ kind: "actor", name: "Ada" }],
        },
      ],
    });
    const onOpenFile = vi.fn();
    const { el, unmount } = await mount(h(TastePage, { onOpenFile }));
    await flush();
    expect(el.textContent).toContain("看過 8 部，6 部有評分，平均 4.5 星");
    expect(el.textContent).toContain("因為你喜歡：演員 Ada");
    await act(async () => button(el, "card").click());
    expect(onOpenFile).toHaveBeenCalledWith(9);
    await act(async () => button(el, "Ada").click());
    expect(window.location.hash).toBe("#/?tags=3");
    await unmount();
  });
});
