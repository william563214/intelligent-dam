import { describe, expect, it } from "vitest";
import {
  clamp_min_free_disk_mb,
  default_min_free_disk_mb,
  default_thumbnail_density,
  max_min_free_disk_mb,
  parse_min_free_disk_mb_input,
  parse_thumbnail_density,
  thumbnail_density_frame_count,
  thumbnail_density_sprite_grid,
  thumbnail_density_vtt_interval_secs,
} from "./thumbnailMediaSettings";

describe("thumbnailMediaSettings", () => {
  it("parses density leniently with medium default", () => {
    expect(parse_thumbnail_density("low")).toBe("low");
    expect(parse_thumbnail_density("HIGH")).toBe("high");
    expect(parse_thumbnail_density("ultra")).toBe(default_thumbnail_density);
    expect(parse_thumbnail_density(undefined)).toBe(default_thumbnail_density);
  });

  it("maps density to sprite grid and frame counts", () => {
    expect(thumbnail_density_sprite_grid("low")).toEqual({ cols: 5, rows: 5 });
    expect(thumbnail_density_sprite_grid("medium")).toEqual({
      cols: 10,
      rows: 10,
    });
    expect(thumbnail_density_sprite_grid("high")).toEqual({
      cols: 10,
      rows: 15,
    });
    expect(thumbnail_density_frame_count("low")).toBe(25);
    expect(thumbnail_density_frame_count("medium")).toBe(100);
    expect(thumbnail_density_frame_count("high")).toBe(150);
  });

  it("computes VTT interval from duration and density", () => {
    expect(thumbnail_density_vtt_interval_secs("medium", 100)).toBe(1);
    expect(thumbnail_density_vtt_interval_secs("low", 100)).toBe(4);
    expect(thumbnail_density_vtt_interval_secs("high", 150)).toBe(1);
    expect(thumbnail_density_vtt_interval_secs("medium", 0)).toBe(0);
  });

  it("clamps min free disk mb including zero disable", () => {
    expect(clamp_min_free_disk_mb(0)).toBe(0);
    expect(clamp_min_free_disk_mb(500)).toBe(500);
    expect(clamp_min_free_disk_mb(-3)).toBe(0);
    expect(clamp_min_free_disk_mb(Number.NaN)).toBe(default_min_free_disk_mb);
    expect(clamp_min_free_disk_mb(9_999_999)).toBe(max_min_free_disk_mb);
  });

  it("parses empty disk mb input as default not zero", () => {
    expect(parse_min_free_disk_mb_input("")).toBe(default_min_free_disk_mb);
    expect(parse_min_free_disk_mb_input("   ")).toBe(default_min_free_disk_mb);
    expect(parse_min_free_disk_mb_input("0")).toBe(0);
    expect(parse_min_free_disk_mb_input("250")).toBe(250);
  });
});
