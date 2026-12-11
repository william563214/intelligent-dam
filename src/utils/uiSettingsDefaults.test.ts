import { describe, expect, it } from "vitest";
import {
  clamp_default_page_size,
  parse_app_log_level,
  parse_default_library_view,
} from "./uiSettingsDefaults";

describe("uiSettingsDefaults", () => {
  it("parses library view and log level with fallbacks", () => {
    expect(parse_default_library_view("wall")).toBe("wall");
    expect(parse_default_library_view("nope")).toBe("grid");
    expect(parse_app_log_level("debug")).toBe("debug");
    expect(parse_app_log_level("nope")).toBe("info");
  });

  it("clamps page size into 10..=200", () => {
    expect(clamp_default_page_size(40)).toBe(40);
    expect(clamp_default_page_size(5)).toBe(10);
    expect(clamp_default_page_size(999)).toBe(200);
    expect(clamp_default_page_size("48")).toBe(48);
    expect(clamp_default_page_size(Number.NaN, 40)).toBe(40);
  });
});
