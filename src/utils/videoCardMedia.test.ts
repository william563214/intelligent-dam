import { describe, expect, it } from "vitest";
import {
  format_duration_seconds,
  is_organized,
  resolution_label,
  should_show_pending_marker,
  should_show_status_badge,
} from "./videoCardMedia";

describe("videoCardMedia", () => {
  it("formats duration and hides invalid or zero values", () => {
    expect(format_duration_seconds(5025)).toBe("1:23:45");
    expect(format_duration_seconds(754)).toBe("12:34");
    expect(format_duration_seconds(0)).toBeNull();
    expect(format_duration_seconds(-0.1)).toBeNull();
    expect(format_duration_seconds(null)).toBeNull();
    expect(format_duration_seconds(undefined)).toBeNull();
    expect(format_duration_seconds(Number.NaN)).toBeNull();
    expect(format_duration_seconds(-1)).toBeNull();
  });

  it("maps resolution labels by short edge", () => {
    expect(resolution_label(1920, 1080)).toBe("1080p");
    expect(resolution_label(1280, 720)).toBe("720p");
    expect(resolution_label(3840, 2160)).toBe("4K");
    expect(resolution_label(1080, 1920)).toBe("1080p");
    expect(resolution_label(null, null)).toBeNull();
    expect(resolution_label(0, 0)).toBeNull();
    expect(resolution_label(640, 360)).toBe("360p");
  });

  it("hides ready status badge and shows pending markers", () => {
    expect(should_show_status_badge("ready")).toBe(false);
    expect(should_show_status_badge("scrape_failed")).toBe(true);
    expect(should_show_pending_marker("ready", false, false)).toBe(false);
    expect(should_show_pending_marker("ready", true, false)).toBe(true);
    expect(should_show_pending_marker("ready", false, true)).toBe(true);
    expect(should_show_pending_marker("processing", false, false)).toBe(true);
    expect(is_organized("2024-01-01")).toBe(true);
    expect(is_organized(null)).toBe(false);
    expect(is_organized("  ")).toBe(false);
  });
});
