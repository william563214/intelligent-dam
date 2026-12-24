import type { WallVersion } from "../types";
import { resolution_label } from "./videoCardMedia";

export const tile_width = 256;
export const tile_height = 144;
const gap = 8;
/** Empty border so the outermost covers can be dragged off the screen edge */
export const wall_margin = 48;

export interface Point {
  x: number;
  y: number;
}

export interface Size {
  width: number;
  height: number;
}

/** Columns that make the whole wall about as wide as a screen, not a long strip */
export function wall_columns(count: number): number {
  const screen_ratio = 1.6;
  const tile_ratio = (tile_width + gap) / (tile_height + gap);
  return Math.max(1, Math.ceil(Math.sqrt((count * screen_ratio) / tile_ratio)));
}

export function tile_position(index: number, columns: number): Point {
  return {
    x: (index % columns) * (tile_width + gap),
    y: Math.floor(index / columns) * (tile_height + gap),
  };
}

function clamp_axis(value: number, wall: number, view: number): number {
  if (wall + wall_margin * 2 <= view) return Math.round((view - wall) / 2);
  return Math.min(wall_margin, Math.max(view - wall - wall_margin, value));
}

/** Keep the wall on screen; a wall smaller than the screen stays centred */
export function clamp_offset(
  offset: Point,
  count: number,
  columns: number,
  view: Size
): Point {
  const rows = Math.ceil(count / columns);
  const used_columns = Math.min(count, columns);
  return {
    x: clamp_axis(
      offset.x,
      used_columns * (tile_width + gap) - gap,
      view.width
    ),
    y: clamp_axis(offset.y, rows * (tile_height + gap) - gap, view.height),
  };
}

/** Indexes of the covers on screen plus one row and column around them */
export function visible_indexes(
  offset: Point,
  count: number,
  columns: number,
  view: Size
): number[] {
  const step_x = tile_width + gap;
  const step_y = tile_height + gap;
  const first_col = Math.max(0, Math.floor(-offset.x / step_x) - 1);
  const last_col = Math.min(
    columns - 1,
    Math.floor((view.width - offset.x) / step_x) + 1
  );
  const first_row = Math.max(0, Math.floor(-offset.y / step_y) - 1);
  const last_row = Math.floor((view.height - offset.y) / step_y) + 1;
  const indexes: number[] = [];
  for (let row = first_row; row <= last_row; row++) {
    for (let col = first_col; col <= last_col; col++) {
      const index = row * columns + col;
      if (index < count) indexes.push(index);
    }
  }
  return indexes;
}

/** Smallest pan that brings a cover fully on screen */
export function reveal_offset(
  offset: Point,
  index: number,
  columns: number,
  view: Size
): Point {
  const tile = tile_position(index, columns);
  const axis = (value: number, start: number, length: number, screen: number) =>
    Math.max(
      wall_margin - start,
      Math.min(screen - wall_margin - start - length, value)
    );
  return {
    x: axis(offset.x, tile.x, tile_width, view.width),
    y: axis(offset.y, tile.y, tile_height, view.height),
  };
}

/** Player box growing out of its cover, kept inside the screen */
export function player_box(tile: Point, view: Size, bar_height: number) {
  const edge = 16;
  const width = Math.max(
    tile_width,
    Math.min(
      960,
      view.width - edge * 2,
      ((view.height - edge * 2 - bar_height) * 16) / 9
    )
  );
  const height = (width * 9) / 16 + bar_height;
  const place = (center: number, length: number, screen: number) =>
    Math.max(edge, Math.min(screen - edge - length, center - length / 2));
  return {
    left: place(tile.x + tile_width / 2, width, view.width),
    top: place(tile.y + tile_height / 2, height, view.height),
    width,
  };
}

function part_number(version: WallVersion): number {
  return Number(version.part?.replace(/\D/g, "") || 0);
}

/** Where to go when a part ends: the next part, in the same resolution if any */
export function next_part_index(
  versions: WallVersion[],
  index: number
): number {
  const current = versions[index];
  if (!current?.part) return -1;
  const later = versions
    .map(part_number)
    .filter((part) => part > part_number(current));
  if (later.length === 0) return -1;
  const next = Math.min(...later);
  const same_size = versions.findIndex(
    (v) => part_number(v) === next && v.height === current.height
  );
  return same_size >= 0
    ? same_size
    : versions.findIndex((v) => part_number(v) === next);
}

/** `CD1 · 1080p`; falls back to the file name when that is not unique */
export function version_labels(versions: WallVersion[]): string[] {
  const labels = versions.map((v) =>
    [v.part?.toUpperCase(), resolution_label(v.width, v.height)]
      .filter(Boolean)
      .join(" · ")
  );
  return labels.map((label, i) =>
    label && labels.indexOf(label) === labels.lastIndexOf(label)
      ? label
      : versions[i].fileName
  );
}
