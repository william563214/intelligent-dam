import { describe, expect, it } from "vitest";
import type { WallVersion } from "../types";
import {
  clamp_offset,
  next_part_index,
  player_box,
  reveal_offset,
  tile_position,
  version_labels,
  visible_indexes,
  wall_columns,
} from "./playWall";

const view = { width: 1400, height: 900 };

const version = (
  fileId: number,
  part: string | null,
  height: number
): WallVersion => ({
  fileId,
  fileName: `file-${fileId}.mp4`,
  part,
  width: (height * 16) / 9,
  height,
});

describe("play wall layout", () => {
  it("renders only what is near the screen for thousands of covers", () => {
    const count = 5000;
    const columns = wall_columns(count);
    const middle = clamp_offset({ x: -5000, y: -4000 }, count, columns, view);
    const shown = visible_indexes(middle, count, columns, view);
    expect(shown.length).toBeLessThan(110);
    // Every cover that touches the screen is among them
    for (let index = 0; index < count; index++) {
      const tile = tile_position(index, columns);
      const left = tile.x + middle.x;
      const top = tile.y + middle.y;
      const on_screen =
        left < view.width &&
        left + 256 > 0 &&
        top < view.height &&
        top + 144 > 0;
      if (on_screen) expect(shown).toContain(index);
    }
  });

  it("cannot be dragged away and centres a small wall", () => {
    const columns = wall_columns(1000);
    const far = clamp_offset({ x: 9999, y: -999999 }, 1000, columns, view);
    expect(visible_indexes(far, 1000, columns, view).length).toBeGreaterThan(0);
    expect(far.x).toBe(48);
    const one = clamp_offset({ x: -500, y: 0 }, 1, wall_columns(1), view);
    expect(one).toEqual({ x: 572, y: 378 });
  });

  it("reveals a cover outside the screen and leaves visible ones alone", () => {
    const columns = wall_columns(1000);
    const start = { x: 48, y: 48 };
    expect(reveal_offset(start, 0, columns, view)).toEqual(start);
    const last = reveal_offset(start, 999, columns, view);
    const tile = tile_position(999, columns);
    expect(tile.x + last.x + 256).toBeLessThanOrEqual(view.width);
    expect(tile.y + last.y + 144).toBeLessThanOrEqual(view.height);
  });

  it("keeps the player on screen, also in a small window", () => {
    for (const size of [view, { width: 390, height: 700 }]) {
      const box = player_box({ x: -100, y: size.height - 20 }, size, 96);
      expect(box.left).toBeGreaterThanOrEqual(16);
      expect(box.left + box.width).toBeLessThanOrEqual(size.width - 16);
      const bottom = box.top + (box.width * 9) / 16 + 96;
      expect(box.top).toBeGreaterThanOrEqual(16);
      expect(bottom).toBeLessThanOrEqual(size.height - 16);
    }
  });
});

describe("play wall versions", () => {
  it("goes to the next part in the same resolution", () => {
    const versions = [
      version(1, "CD1", 2160),
      version(2, "CD1", 1080),
      version(3, "cd2", 2160),
      version(4, "cd2", 1080),
      version(5, "CD10", 720),
    ];
    expect(next_part_index(versions, 1)).toBe(3);
    expect(next_part_index(versions, 3)).toBe(4);
    expect(next_part_index(versions, 4)).toBe(-1);
    // Two versions of one release are not parts
    expect(
      next_part_index([version(1, null, 1080), version(2, null, 720)], 0)
    ).toBe(-1);
  });

  it("names versions by part and size, or by file when unclear", () => {
    expect(
      version_labels([version(1, "cd1", 1080), version(2, null, 720)])
    ).toEqual(["CD1 · 1080p", "720p"]);
    expect(
      version_labels([version(1, null, 1080), version(2, null, 1080)])
    ).toEqual(["file-1.mp4", "file-2.mp4"]);
  });
});
