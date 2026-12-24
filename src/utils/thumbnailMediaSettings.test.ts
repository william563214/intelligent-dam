import { describe, expect, it } from "vitest";
import {
  clamp_min_free_disk_mb,
  default_min_free_disk_mb,
  default_thumbnail_density,
  max_min_free_disk_mb,
  parse_thumbnail_density,
} from "./thumbnailMediaSettings";

describe("thumbnailMediaSettings", () => {
  it("parses density leniently with medium default", () => {
    expect(parse_thumbnail_density("low")).toBe("low");
    expect(parse_thumbnail_density("HIGH")).toBe("high");
    expect(parse_thumbnail_density("ultra")).toBe(default_thumbnail_density);
    expect(parse_thumbnail_density(undefined)).toBe(default_thumbnail_density);
  });

  it("clamps min free disk mb including zero disable", () => {
    expect(clamp_min_free_disk_mb(0)).toBe(0);
    expect(clamp_min_free_disk_mb(500)).toBe(500);
    expect(clamp_min_free_disk_mb(-3)).toBe(0);
    expect(clamp_min_free_disk_mb(Number.NaN)).toBe(default_min_free_disk_mb);
    expect(clamp_min_free_disk_mb(9_999_999)).toBe(max_min_free_disk_mb);
  });
});
