import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  default_library_view_mode,
  library_view_mode_storage_key,
  parse_library_view_mode,
  peek_library_view_mode,
  read_library_view_mode,
  resolve_library_view_mode,
  write_library_view_mode,
} from "./libraryViewMode";

describe("libraryViewMode", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("parses known modes and falls back for invalid values", () => {
    expect(parse_library_view_mode("grid")).toBe("grid");
    expect(parse_library_view_mode("list")).toBe("list");
    expect(parse_library_view_mode("wall")).toBe("wall");
    expect(parse_library_view_mode("cards")).toBe(default_library_view_mode);
    expect(parse_library_view_mode(null)).toBe(default_library_view_mode);
    expect(parse_library_view_mode(undefined)).toBe(default_library_view_mode);
  });

  it("reads and writes localStorage with the project key", () => {
    write_library_view_mode("wall");
    expect(localStorage.getItem(library_view_mode_storage_key)).toBe("wall");
    expect(read_library_view_mode()).toBe("wall");
  });

  it("falls back when storage getItem throws", () => {
    const storage = {
      getItem: () => {
        throw new Error("blocked");
      },
    };
    expect(read_library_view_mode(storage)).toBe(default_library_view_mode);
  });

  it("ignores write failures without throwing", () => {
    const storage = {
      setItem: () => {
        throw new Error("quota");
      },
    };
    expect(() => write_library_view_mode("list", storage)).not.toThrow();
  });

  it("skips write when storage is unavailable", () => {
    const setItem = vi.fn();
    write_library_view_mode("list", null);
    expect(setItem).not.toHaveBeenCalled();
    expect(read_library_view_mode(null)).toBe(default_library_view_mode);
  });

  it("peeks null when unset and resolves settings fallback", () => {
    expect(peek_library_view_mode()).toBeNull();
    expect(resolve_library_view_mode("wall")).toBe("wall");
    write_library_view_mode("list");
    expect(peek_library_view_mode()).toBe("list");
    expect(resolve_library_view_mode("wall")).toBe("list");
  });

  it("falls back when accessing localStorage itself throws SecurityError", () => {
    const descriptor = Object.getOwnPropertyDescriptor(
      globalThis,
      "localStorage"
    );
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      get() {
        throw new DOMException("blocked", "SecurityError");
      },
    });
    try {
      expect(read_library_view_mode()).toBe(default_library_view_mode);
      expect(() => write_library_view_mode("wall")).not.toThrow();
    } finally {
      if (descriptor) {
        Object.defineProperty(globalThis, "localStorage", descriptor);
      }
    }
  });
});

