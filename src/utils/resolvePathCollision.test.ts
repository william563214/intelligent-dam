import { beforeEach, describe, expect, it, vi } from "vitest";

const resolve_mock = vi.fn();

vi.mock("../api", () => ({
  resolvePathCollision: (...args: unknown[]) => resolve_mock(...args),
}));

import {
  collision_success_message,
  confirm_overwrite_message,
  handle_resolve_path_collision,
} from "./resolvePathCollision";

describe("resolvePathCollision helpers", () => {
  beforeEach(() => {
    resolve_mock.mockReset();
  });

  it("confirm_overwrite_message includes path", () => {
    const message = confirm_overwrite_message("/lib/a.mp4");
    expect(message).toContain("/lib/a.mp4");
    expect(message).toContain("資源回收筒");
    expect(message).not.toContain("不可復原");
  });

  it("collision_success_message covers actions", () => {
    expect(collision_success_message("skip", 1)).toContain("跳過");
    expect(collision_success_message("suffix", 2, "/x_2.mp4")).toContain(
      "/x_2.mp4"
    );
    expect(collision_success_message("overwrite", 3, "/x.mp4")).toContain(
      "資源回收筒"
    );
    const kept = collision_success_message("overwrite", 3, "/x.mp4", "/x.mp4.idam-bak");
    expect(kept).toContain("/x.mp4.idam-bak");
    expect(kept).not.toContain("已移到");
  });

  it("handle_resolve_path_collision cancels overwrite when dialog declines", async () => {
    const result = await handle_resolve_path_collision(
      1,
      "overwrite",
      "/lib/a.mp4",
      () => false
    );
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.error).toBe("已取消覆蓋");
    }
    expect(resolve_mock).not.toHaveBeenCalled();
  });

  it("handle_resolve_path_collision passes confirmed on overwrite", async () => {
    resolve_mock.mockResolvedValue({
      kind: "overwrite",
      file: { file: { id: 5 }, metadata: null, tags: [] },
      newPath: "/lib/a.mp4",
    });
    const result = await handle_resolve_path_collision(
      5,
      "overwrite",
      "/lib/a.mp4",
      () => true
    );
    expect(result.ok).toBe(true);
    expect(resolve_mock).toHaveBeenCalledWith(5, "overwrite", true);
  });

  it("handle_resolve_path_collision suffix without confirm flag", async () => {
    resolve_mock.mockResolvedValue({
      kind: "suffix",
      file: { file: { id: 2 }, metadata: null, tags: [] },
      newPath: "/lib/a_2.mp4",
    });
    const result = await handle_resolve_path_collision(
      2,
      "suffix",
      "/lib/a.mp4",
      () => true
    );
    expect(result.ok).toBe(true);
    expect(resolve_mock).toHaveBeenCalledWith(2, "suffix", false);
  });

  it("asks before it gives up the old video of an interrupted overwrite", async () => {
    const refusal = "上次覆蓋中斷，原本的影片還沒放回去（/Volumes/D/a.mp4.idam-bak）。";
    for (const answer of [false, true]) {
      resolve_mock.mockReset();
      resolve_mock.mockRejectedValueOnce(refusal);
      resolve_mock.mockResolvedValue({ kind: "skip", file: {} });
      const confirm = vi.fn((_message: string) => answer);
      const result = await handle_resolve_path_collision(4, "skip", "/x", confirm);
      const asked = confirm.mock.calls[0][0];
      expect(asked).toContain("/Volumes/D/a.mp4.idam-bak");
      expect(asked).toContain("不會自動放回去");
      expect(asked).toContain("-2、-3");
      expect(asked).toContain("先確認內容");
      expect(result.ok).toBe(answer);
      expect(resolve_mock.mock.calls).toEqual(
        answer ? [[4, "skip", false], [4, "skip", true]] : [[4, "skip", false]]
      );
    }
    // The other buttons have no such way out
    resolve_mock.mockReset();
    resolve_mock.mockRejectedValue(refusal);
    const confirm = vi.fn(() => true);
    await handle_resolve_path_collision(4, "suffix", "/x", confirm);
    expect(confirm).not.toHaveBeenCalled();
  });

  it("handle_resolve_path_collision surfaces API failure", async () => {
    resolve_mock.mockRejectedValue(new Error("boom"));
    const result = await handle_resolve_path_collision(
      3,
      "skip",
      "/lib/a.mp4",
      () => true
    );
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.error).toBe("boom");
    }
  });
});
