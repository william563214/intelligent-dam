import { describe, expect, it } from "vitest";
import {
  file_detail_missing_message,
  format_app_route,
  library_draft_from_search,
  library_draft_to_search,
  parse_app_route,
  parse_detail_tab,
  parse_library_draft_string,
  resolve_library_draft_from_hash,
  safe_external_href,
  search_has_library_filters,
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

    const tags = parse_app_route("#/tags");
    expect(tags.kind).toBe("tab");
    if (tags.kind === "tab") expect(tags.tab).toBe("tags");
    const studios = parse_app_route("#/studios");
    expect(studios.kind).toBe("tab");
    if (studios.kind === "tab") expect(studios.tab).toBe("studios");
    const actors = parse_app_route("#/actors");
    expect(actors.kind).toBe("tab");
    if (actors.kind === "tab") expect(actors.tab).toBe("actors");
    const folders = parse_app_route("#/folders");
    expect(folders.kind).toBe("tab");
    if (folders.kind === "tab") expect(folders.tab).toBe("folders");
  });

  it("round-trips library draft via search params", () => {
    const draft = default_library_filter_draft();
    draft.titleContains = "clip";
    draft.status = "ready";
    draft.studio = "Acme";
    draft.pathPrefix = "/videos";
    draft.hasMetadata = "no";
    draft.tagIds = [7, 9];
    draft.pendingKind = "review";
    draft.sortBy = "size";
    draft.sortDir = "asc";
    draft.page = 4;
    draft.pageSize = 20;

    const encoded = library_draft_to_search(draft).toString();
    expect(encoded).toContain("pending=review");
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

  it("falls back to browser for invalid hashes without throwing (S2)", () => {
    const remembered = default_library_filter_draft();
    remembered.studio = "KeepMe";
    expect(() => parse_app_route("#//", remembered)).not.toThrow();
    expect(() => parse_app_route("#/\\", remembered)).not.toThrow();
    const bad = parse_app_route("#//", remembered);
    expect(bad.kind).toBe("tab");
    if (bad.kind === "tab") {
      expect(bad.tab).toBe("browser");
      expect(bad.library.studio).toBe("KeepMe");
    }
  });

  it("rejects unsafe file ids (S2)", () => {
    const route = parse_app_route("#/files/1e309");
    // Number("1e309") is not a safe integer path match fails \d+ only so this is browser
    expect(route.kind).toBe("tab");
  });

  it("uses remembered draft only when hash has no filter keys (S3)", () => {
    const remembered = default_library_filter_draft();
    remembered.studio = "RememberedStudio";
    remembered.tagIds = [9];
    remembered.page = 5;

    const no_keys = resolve_library_draft_from_hash(
      new URLSearchParams(""),
      remembered
    );
    expect(no_keys.studio).toBe("RememberedStudio");
    expect(no_keys.tagIds).toEqual([9]);
    expect(no_keys.page).toBe(5);

    const with_page = new URLSearchParams("page=2");
    expect(search_has_library_filters(with_page)).toBe(true);
    const from_hash = resolve_library_draft_from_hash(with_page, remembered);
    expect(from_hash.page).toBe(2);
    expect(from_hash.studio).toBe("");
    expect(from_hash.tagIds).toEqual([]);
  });

  it("only allows http(s) external hrefs (N1)", () => {
    expect(safe_external_href("https://example.com/a")).toContain("https://");
    expect(safe_external_href("http://example.com")).toContain("http://");
    expect(safe_external_href("javascript:alert(1)")).toBeNull();
    expect(safe_external_href("file:///tmp/x")).toBeNull();
    expect(safe_external_href(null)).toBeNull();
  });
});
