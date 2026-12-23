/// <reference types="vite/client" />
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  resolveSuspectedDuplicate: vi.fn(),
  resolvePathCollision: vi.fn(),
  listDuplicateTombstones: vi.fn(async () => []),
  removeDuplicateTombstone: vi.fn(async () => true),
}));
vi.mock("../api", () => api);

import { ask } from "./ask";
import { handle_resolve_path_collision } from "./resolvePathCollision";
import { handle_resolve_suspected } from "./resolveSuspectedDuplicate";
import { remove_tombstone_and_refresh } from "./tombstoneSettings";

describe("ask", () => {
  beforeEach(() => vi.clearAllMocks());
  afterEach(() => vi.restoreAllMocks());

  /** The dialog plugin makes `window.confirm` answer with a Promise */
  const answer = (value: boolean) =>
    vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => value) as never);

  it("gives the user's answer, not the pending question", async () => {
    answer(false);
    expect(await ask("?")).toBe(false);
    answer(true);
    expect(await ask("?")).toBe(true);
  });

  it("is the only way the app asks", () => {
    const files = import.meta.glob<string>(
      ["../**/*.{ts,tsx}", "!../**/*.test.ts", "!./ask.ts"],
      { query: "?raw", import: "default", eager: true }
    );
    expect(Object.keys(files).length).toBeGreaterThan(50);
    // `=> window.confirm(...)` hands the answer to an async caller, which waits
    const unsafe =
      /(?<!=>\s*)(?<![\w.])(?:window\.)?confirm\(|(?<!await )(?<![\w.])ask\(/;
    const found = Object.entries(files)
      .filter(([, text]) => unsafe.test(text))
      .map(([path]) => path);
    expect(found).toEqual([]);
  });

  const actions = [
    {
      name: "overwrite",
      run: () => handle_resolve_path_collision(1, "overwrite", "/lib/a.mp4"),
      command: api.resolvePathCollision,
    },
    {
      name: "confirm duplicate",
      run: () => handle_resolve_suspected(1, "confirm"),
      command: api.resolveSuspectedDuplicate,
    },
    {
      name: "remove tombstone",
      run: () => remove_tombstone_and_refresh(1),
      command: api.removeDuplicateTombstone,
    },
  ];
  it.each(actions)("$name waits for a yes", async ({ run, command }) => {
    answer(false);
    expect((await run()).ok).toBe(false);
    expect(command).not.toHaveBeenCalled();
    answer(true);
    expect((await run()).ok).toBe(true);
    expect(command).toHaveBeenCalledTimes(1);
  });
});
