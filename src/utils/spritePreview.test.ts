import { describe, expect, it } from "vitest";
import {
  build_default_preview,
  css_url,
  cue_at_progress,
  idle_sprite_first_cell_style,
  parse_vtt_content,
  parse_vtt_timestamp,
  scrub_background_style,
  should_show_idle_sprite_first_cell,
  sprite_grid_cols,
  sprite_grid_rows,
  sprite_path_from_stored,
  sprite_preview_should_load,
} from "./spritePreview";

describe("spritePreview", () => {
  it("parses vtt timestamps", () => {
    expect(parse_vtt_timestamp("00:01:02.500")).toBe(62.5);
  });

  it("maps stored vtt path to sibling sprite jpg", () => {
    expect(sprite_path_from_stored("/tmp/intelligent_dam/sprite_1.vtt")).toBe(
      "/tmp/intelligent_dam/sprite_1.jpg"
    );
  });

  it("parses vtt cues and sprite path", () => {
    const sample_vtt = `WEBVTT

00:00:00.000 --> 00:00:01.000
sprite_9.jpg#xywh=0,0,160,90

00:00:01.000 --> 00:00:02.000
sprite_9.jpg#xywh=160,0,160,90

00:00:02.000 --> 00:00:03.000
sprite_9.jpg#xywh=320,0,160,90
`;

    const parsed = parse_vtt_content(
      sample_vtt,
      "/tmp/intelligent_dam/sprite_9.vtt"
    );
    expect(parsed).not.toBeNull();
    expect(parsed!.sprite_path).toBe("/tmp/intelligent_dam/sprite_9.jpg");
    expect(parsed!.cols).toBe(3);
    expect(parsed!.rows).toBe(1);
    expect(parsed!.cues).toHaveLength(3);
    expect(cue_at_progress(parsed!, 0.5).x).toBe(160);
    expect(cue_at_progress(parsed!, 1).x).toBe(320);
  });

  it("builds default 10x10 preview and scrubs by progress", () => {
    const fallback = build_default_preview("/tmp/intelligent_dam/sprite_2.jpg");
    expect(fallback.cues).toHaveLength(100);
    expect(cue_at_progress(fallback, 0).x).toBe(0);
    expect(cue_at_progress(fallback, 0.99).x).toBe(1440);

    const style = scrub_background_style(
      fallback,
      cue_at_progress(fallback, 0.15),
      "asset://sprite"
    );
    expect(String(style.backgroundSize)).toMatch(/1000%/);
    // CSS percentages: 0% shows the first cell and 100% the last one
    const cell = (col: number, row: number) =>
      scrub_background_style(
        fallback,
        { ...fallback.cues[0], x: col * 160, y: row * 90 },
        "asset://sprite"
      ).backgroundPosition;
    expect(cell(0, 0)).toBe("0% 0%");
    expect(cell(9, 9)).toBe("100% 100%");
    const [x, y] = String(cell(3, 6)).split(" ").map(parseFloat);
    expect(x).toBeCloseTo((3 / 9) * 100);
    expect(y).toBeCloseTo((6 / 9) * 100);
    const strip = { ...fallback, cols: 3, rows: 1 };
    const last = { ...fallback.cues[0], x: 320 };
    expect(scrub_background_style(strip, last, "a").backgroundPosition).toBe(
      "100% 0%"
    );
  });

  it("loads sprite preview only after first hover", () => {
    expect(sprite_preview_should_load(false, "/tmp/sprite.vtt")).toBe(false);
    expect(sprite_preview_should_load(true, null)).toBe(false);
    expect(sprite_preview_should_load(true, "")).toBe(false);
    expect(sprite_preview_should_load(true, "/tmp/sprite.vtt")).toBe(true);
  });

  it("shows idle first sprite cell only when cover is missing", () => {
    expect(should_show_idle_sprite_first_cell(true, "/tmp/sprite.vtt")).toBe(
      false
    );
    expect(should_show_idle_sprite_first_cell(false, null)).toBe(false);
    expect(should_show_idle_sprite_first_cell(false, "")).toBe(false);
    expect(should_show_idle_sprite_first_cell(false, "/tmp/sprite.vtt")).toBe(
      true
    );

    expect(sprite_grid_cols).toBe(10);
    expect(sprite_grid_rows).toBe(10);
    const style = idle_sprite_first_cell_style("asset://sprite.jpg");
    expect(String(style.backgroundSize)).toBe(
      `${sprite_grid_cols * 100}% ${sprite_grid_rows * 100}%`
    );
    expect(String(style.backgroundPosition)).toBe("0% 0%");
    expect(String(style.backgroundImage)).toContain("asset://sprite.jpg");
  });

  it("escapes quotes and parentheses in css url()", () => {
    expect(css_url('a"b(c)d')).toBe('url("a\\"b\\(c\\)d")');
  });
});
