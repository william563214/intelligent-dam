import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const api = vi.hoisted(() => ({
  followName: vi.fn(),
  searchFollowCandidates: vi.fn(),
  unfollow: vi.fn(),
}));
vi.mock("../api", () => api);

import FollowButton from "./FollowButton";

const ada = { remoteId: "1", name: "Ada", note: "JP" };

async function start() {
  const onChanged = vi.fn();
  const view = await mount(
    h(FollowButton, { kind: "actor", name: "Ada", onChanged })
  );
  await act(async () => view.el.querySelector("button")!.click());
  await flush();
  return { ...view, onChanged };
}

describe("FollowButton", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.followName.mockResolvedValue({ lastError: null });
  });

  it("follows directly only when there is one exact match", async () => {
    api.searchFollowCandidates.mockResolvedValue([ada]);
    const { onChanged, unmount } = await start();
    expect(api.followName).toHaveBeenCalledWith("actor", "Ada", ada);
    expect(onChanged).toHaveBeenCalled();
    await unmount();
  });

  it("asks which one when names are ambiguous", async () => {
    const other = { remoteId: "2", name: "Ada", note: "US" };
    api.searchFollowCandidates.mockResolvedValue([ada, other]);
    const { el, unmount } = await start();
    expect(api.followName).not.toHaveBeenCalled();
    const choice = Array.from(el.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("US")
    )!;
    await act(async () => choice.click());
    expect(api.followName).toHaveBeenCalledWith("actor", "Ada", other);
    await unmount();
  });

  it("says so when the source has no such name", async () => {
    api.searchFollowCandidates.mockResolvedValue([]);
    const { el, unmount } = await start();
    expect(el.querySelector("[role=alert]")?.textContent).toContain("找不到");
    expect(api.followName).not.toHaveBeenCalled();
    await unmount();
  });
});
