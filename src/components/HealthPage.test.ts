import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

vi.mock("../api", () => ({
  getHealthReport: async () => ({
    total: 9,
    items: [
      { key: "missingCover", count: 3, query: { health: "missingCover" } },
      { key: "lowQuality", count: 0, query: { maxLongSide: 1200 } },
    ],
  }),
}));

describe("HealthPage", () => {
  it("opens the matching library list from a count", async () => {
    const { default: HealthPage } = await import("./HealthPage");
    const { el, unmount } = await mount(h(HealthPage, {}));
    await flush();
    const [cover, low] = Array.from(el.querySelectorAll("button"));
    expect(cover.textContent).toContain("3");
    expect(low.disabled).toBe(true);
    await act(async () => cover.click());
    expect(window.location.hash).toBe("#/?health=missingCover");
    await unmount();
  });
});
