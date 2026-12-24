import { describe, expect, it } from "vitest";
import { wanted_bookmarklet } from "./wantedBookmarklet";

function run(selection: string, title: string): string {
  const location = { href: "" };
  new Function(
    "getSelection",
    "document",
    "location",
    wanted_bookmarklet.replace(/^javascript:/, "")
  )(() => selection, { title }, location);
  return location.href;
}

describe("wanted bookmarklet", () => {
  it("sends the selection, or the title when nothing is selected", () => {
    expect(run("  SSNI-644\n", "Title")).toBe("idam://want?text=SSNI-644");
    expect(run("", "ABP-123 標題 | 網站")).toBe(
      `idam://want?text=${encodeURIComponent("ABP-123 標題 | 網站")}`
    );
  });

  it("stays within what the program accepts", () => {
    const link = new URL(run(`A&text=B#\n\t${"字".repeat(500)}`, ""));
    expect([...link.searchParams.keys()]).toEqual(["text"]);
    expect(link.hash).toBe("");
    const text = link.searchParams.get("text")!;
    expect(text.length).toBe(200);
    expect(text).not.toMatch(/[\n\t]/);
  });

  it("is one line without characters a bookmark would change", () => {
    expect(wanted_bookmarklet).not.toMatch(/[\n%"]/);
  });
});
