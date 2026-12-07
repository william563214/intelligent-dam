import { describe, expect, it } from "vitest";
import {
  file_detail_missing_message,
  format_app_route,
  library_draft_from_search,
  library_draft_to_search,
  parse_app_route,
  parse_detail_tab,
  parse_library_draft_string,
  serialize_library_draft,
} from "./appRoute";
import { default_library_filter_draft } from "./libraryQuery";

describe("appRoute", () => {
  it("parses file detail hashes and detail tabs", () => {
    const route = parse_app_route("#/files/42?tab=metadata&status=ready&page=3");
    expect(route).toEqual({
      kind: "file",
      fileId: 42,
      detailTab: "metadata",
      library: expect.objectContaining({
        status: "ready",
        page: 3,
      }),
    });
    expect(parse_detail_tab("file")).toBe("file");
    expect(parse_detail_tab("nope")).toBe("overview");
  });

  it("parses tab routes and library query params", () => {
    const browser = parse_app_route(
      "#/?q=hello&studio=StudioX&tags=1,2&sortBy=title&sortDir=asc&pageSize=20&meta=yes"
    );
    expect(browser.kind).toBe("tab");
    if (browser.kind !== "tab") return;
    expect(browser.tab).toBe("browser");
    expect(browser.library.titleContains).toBe("hello");
    expect(browser.library.studio).toBe("StudioX");
    expect(browser.library.tagIds).toEqual([1, 2]);
    expect(browser.library.sortBy).toBe("title");
    expect(browser.library.sortDir).toBe("asc");
    expect(browser.library.pageSize).toBe(20);
    expect(browser.library.hasMetadata).toBe("yes");

    const organize = parse_app_route("#/organize");
    expect(organize.kind).toBe("tab");
    if (organize.kind === "tab") expect(organize.tab).toBe("organize");
    const settings = parse_app_route("#/settings");
    expect(settings.kind).toBe("tab");
    if (settings.kind === "tab") expect(settings.tab).toBe("settings");
  });

  it("round-trips library draft via search params", () => {
    const draft = default_library_filter_draft();
    draft.titleContains = "clip";
    draft.status = "ready";
    draft.studio = "Acme";
    draft.pathPrefix = "/videos";
    draft.hasMetadata = "no";
    draft.tagIds = [7, 9];
    draft.sortBy = "size";
    draft.sortDir = "asc";
    draft.page = 4;
    draft.pageSize = 20;

    const encoded = library_draft_to_search(draft).toString();
    const decoded = library_draft_from_search(new URLSearchParams(encoded));
    expect(decoded).toEqual(draft);

    const via_string = parse_library_draft_string(serialize_library_draft(draft));
    expect(via_string).toEqual(draft);
  });

  it("formats routes so returning to library keeps filters", () => {
    const library = default_library_filter_draft();
    library.status = "scrape_failed";
    library.page = 2;
    const detail = format_app_route({
      kind: "file",
      fileId: 9,
      detailTab: "file",
      library,
    });
    expect(detail).toContain("#/files/9?");
    expect(detail).toContain("tab=file");
    expect(detail).toContain("status=scrape_failed");
    expect(detail).toContain("page=2");

    const back = format_app_route({
      kind: "tab",
      tab: "browser",
      library,
    });
    expect(back).toBe("#/?status=scrape_failed&page=2");
  });

  it("describes missing file ids", () => {
    expect(file_detail_missing_message(15)).toContain("#15");
  });
});
