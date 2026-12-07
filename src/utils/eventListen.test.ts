import { describe, expect, it, vi } from "vitest";
import { settle_listen_promise } from "./eventListen";

describe("settle_listen_promise", () => {
  it("stores unlisten when still mounted", () => {
    const unlisten = vi.fn();
    let stored: (() => void) | undefined;
    settle_listen_promise(false, unlisten, (fn) => {
      stored = fn;
    });
    expect(stored).toBe(unlisten);
    expect(unlisten).not.toHaveBeenCalled();
  });

  it("calls unlisten immediately when already cancelled", () => {
    const unlisten = vi.fn();
    let stored: (() => void) | undefined;
    settle_listen_promise(true, unlisten, (fn) => {
      stored = fn;
    });
    expect(stored).toBeUndefined();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("ignores undefined unlisten", () => {
    let called = false;
    settle_listen_promise(true, undefined, () => {
      called = true;
    });
    expect(called).toBe(false);
  });
});
