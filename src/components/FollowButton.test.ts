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

const ada = { source: "stashdb", remoteId: "1", name: "Ada", note: "JP" };
const answer = (...found: object[]) =>
  api.searchFollowCandidates.mockResolvedValue({ found, problems: [] });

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
    answer(ada);
    const { onChanged, unmount } = await start();
    expect(api.followName).toHaveBeenCalledWith("actor", "Ada", ada);
    expect(onChanged).toHaveBeenCalled();
    await unmount();
  });

  it("asks which one when names are ambiguous", async () => {
    const other = { ...ada, remoteId: "2", note: "US" };
    answer(ada, other);
    const { el, unmount } = await start();
    expect(api.followName).not.toHaveBeenCalled();
    const choice = Array.from(el.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("US")
    )!;
    await act(async () => choice.click());
    expect(api.followName).toHaveBeenCalledWith("actor", "Ada", other);
    await unmount();
  });

  it("follows on every source and asks only where it is unclear", async () => {
    const tpdb = { ...ada, source: "theporndb", remoteId: "7", note: "2005" };
    const other = { ...tpdb, remoteId: "8", note: "2010" };
    answer(ada, tpdb, other);
    const { el, unmount } = await start();
    expect(api.followName.mock.calls.map((c) => c[2])).toEqual([ada]);
    const choices = () =>
      Array.from(el.querySelectorAll<HTMLElement>("[role=group] button"));
    expect(choices().map((b) => b.textContent)).toEqual([
      "AdaThePornDB・2005",
      "AdaThePornDB・2010",
      "取消",
    ]);
    await act(async () => choices()[1].click());
    expect(api.followName).toHaveBeenLastCalledWith("actor", "Ada", other);
    expect(choices()).toEqual([]);
    await unmount();
  });

  it("follows what one source found and says why the other did not", async () => {
    api.searchFollowCandidates.mockResolvedValue({
      found: [ada],
      problems: ["ThePornDB 拒絕存取，請確認 token"],
    });
    const { el, unmount } = await start();
    expect(api.followName).toHaveBeenCalledWith("actor", "Ada", ada);
    expect(el.querySelector("[role=alert]")?.textContent).toContain("ThePornDB");
    await unmount();
  });

  it("stops following on every source at once, after asking", async () => {
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    const { el, unmount } = await mount(
      h(FollowButton, {
        kind: "actor",
        name: "Ada",
        follows: [{ id: 1 }, { id: 2 }] as never,
        onChanged: vi.fn(),
      })
    );
    const click = async () => {
      await act(async () => el.querySelector("button")!.click());
      await flush();
    };
    await click();
    expect(confirm).toHaveBeenCalledWith(expect.stringContaining("2 個來源"));
    expect(api.unfollow).not.toHaveBeenCalled();
    answer = true;
    await click();
    expect(api.unfollow.mock.calls).toEqual([[1], [2]]);
    confirm.mockRestore();
    await unmount();
  });

  it("says so when the source has no such name", async () => {
    answer();
    const { el, unmount } = await start();
    expect(el.querySelector("[role=alert]")?.textContent).toContain("找不到");
    expect(api.followName).not.toHaveBeenCalled();
    await unmount();
  });
});
