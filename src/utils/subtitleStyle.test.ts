import { describe, expect, it } from "vitest";
import {
  default_subtitle_prefs,
  parse_subtitle_prefs,
  subtitle_css,
} from "./subtitleStyle";

describe("subtitle style", () => {
  it("keeps known choices and drops everything else", () => {
    expect(parse_subtitle_prefs(null)).toEqual(default_subtitle_prefs);
    expect(parse_subtitle_prefs("{broken")).toEqual(default_subtitle_prefs);
    expect(parse_subtitle_prefs("null")).toEqual(default_subtitle_prefs);
    expect(
      parse_subtitle_prefs(
        JSON.stringify({
          enabled: false,
          size: "huge",
          color: "red;} body{display:none",
          font: "toString",
        })
      )
    ).toEqual({ ...default_subtitle_prefs, enabled: false, size: "huge" });
  });

  it("writes the chosen look and never the stored text", () => {
    const css = subtitle_css(
      {
        ...default_subtitle_prefs,
        size: "large",
        color: "yellow",
        background: "x;} body{display:none",
      },
      ".v"
    );
    expect(css).toContain(".v::cue");
    expect(css).toContain("font-size: 135%");
    expect(css).toContain("color: #ffe45c");
    expect(css).toContain("background-color: rgba(0, 0, 0, 0.6)");
    expect(css).not.toContain("body");
  });
});
