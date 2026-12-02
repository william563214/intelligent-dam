import { describe, expect, it } from "vitest";
import {
  is_absolute_path,
  organize_paths_absolute_error,
} from "./absolutePath";

describe("is_absolute_path", () => {
  it("accepts unix absolute paths", () => {
    expect(is_absolute_path("/media/library")).toBe(true);
    expect(is_absolute_path("/")).toBe(true);
  });

  it("accepts windows drive and unc paths", () => {
    expect(is_absolute_path("H:/Library")).toBe(true);
    expect(is_absolute_path("H:\\Library")).toBe(true);
    expect(is_absolute_path("\\\\server\\share\\folder")).toBe(true);
    expect(is_absolute_path("//server/share/folder")).toBe(true);
  });

  it("rejects relative paths", () => {
    expect(is_absolute_path("")).toBe(false);
    expect(is_absolute_path("   ")).toBe(false);
    expect(is_absolute_path("library")).toBe(false);
    expect(is_absolute_path("relative/path")).toBe(false);
    expect(is_absolute_path("C:relative")).toBe(false);
  });
});

describe("organize_paths_absolute_error", () => {
  it("allows empty root and absolute values", () => {
    expect(organize_paths_absolute_error("", [])).toBeNull();
    expect(organize_paths_absolute_error("/library", ["/tmp"])).toBeNull();
    expect(
      organize_paths_absolute_error("H:/Library", ["\\\\server\\share"])
    ).toBeNull();
  });

  it("rejects non-absolute root and exclude paths", () => {
    expect(organize_paths_absolute_error("relative", [])).toMatch(/絕對路徑/);
    expect(organize_paths_absolute_error("", ["relative/exclude"])).toMatch(
      /絕對路徑/
    );
  });
});
