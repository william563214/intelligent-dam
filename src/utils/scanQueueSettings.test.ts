import { describe, expect, it } from "vitest";
import {
  clamp_queue_concurrency,
  clamp_queue_max_attempts,
  default_queue_concurrency,
  default_queue_max_attempts,
  format_exclude_patterns_text,
  normalize_scan_exclude_patterns,
  parse_exclude_patterns_text,
} from "./scanQueueSettings";

describe("scanQueueSettings", () => {
  it("clamps queue concurrency to 1..=16", () => {
    expect(clamp_queue_concurrency(0)).toBe(1);
    expect(clamp_queue_concurrency(99)).toBe(16);
    expect(clamp_queue_concurrency(4.7)).toBe(4);
    expect(clamp_queue_concurrency(Number.NaN)).toBe(default_queue_concurrency);
  });

  it("clamps queue max attempts to 1..=10", () => {
    expect(clamp_queue_max_attempts(0)).toBe(1);
    expect(clamp_queue_max_attempts(99)).toBe(10);
    expect(clamp_queue_max_attempts(Number.NaN)).toBe(
      default_queue_max_attempts
    );
  });

  it("normalizes exclude patterns", () => {
    expect(
      normalize_scan_exclude_patterns([" .part ", "", "*.tmp", ".part"])
    ).toEqual(["*.tmp", ".part"]);
  });

  it("parses and formats exclude text", () => {
    expect(parse_exclude_patterns_text(".part, .tmp\n**/samples/**")).toEqual([
      "**/samples/**",
      ".part",
      ".tmp",
    ]);
    expect(format_exclude_patterns_text([".part", "*.tmp"])).toBe(
      ".part\n*.tmp"
    );
  });
});
