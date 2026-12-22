import { describe, expect, it } from "vitest";
import {
  begin_library_request,
  default_library_filter_draft,
  draft_to_library_query,
  draft_to_pending_counts_query,
  empty_library_pending_counts,
  finish_library_request_failure,
  finish_library_request_success,
  library_empty_message,
  library_filters_active,
  library_pending_chip_class,
  library_pending_chip_label,
  library_pending_kind_options,
  library_total_pages,
  next_library_request_id,
  should_apply_library_response,
  should_refresh_library_on_pipeline_progress,
  should_refresh_library_on_scan_cover_progress,
  toggle_tag_id,
  type LibraryRequestGate,
} from "./libraryQuery";

describe("libraryQuery helpers", () => {
  it("builds default draft and detects inactive filters", () => {
    const draft = default_library_filter_draft(40);
    expect(draft.page).toBe(1);
    expect(draft.pageSize).toBe(40);
    expect(draft.sortBy).toBe("createdAt");
    expect(draft.sortDir).toBe("desc");
    expect(library_filters_active(draft)).toBe(false);
  });

  it("maps draft to query payload and clears blank strings", () => {
    const draft = default_library_filter_draft();
    draft.titleContains = "  hello ";
    draft.status = "ready";
    draft.studio = " StudioX ";
    draft.pathPrefix = "/lib/root";
    draft.hasMetadata = "yes";
    draft.tagIds = [3, 5];
    draft.sortBy = "size";
    draft.sortDir = "asc";
    draft.page = 2;
    draft.pageSize = 20;

    expect(draft_to_library_query(draft)).toMatchObject({
      titleContains: "hello",
      status: "ready",
      studio: "StudioX",
      pathPrefix: "/lib/root",
      hasMetadata: true,
      tagIds: [3, 5],
      pendingKind: null,
      sortBy: "size",
      sortDir: "asc",
      page: 2,
      pageSize: 20,
    });

    draft.hasMetadata = "no";
    expect(draft_to_library_query(draft).hasMetadata).toBe(false);
    draft.hasMetadata = "";
    expect(draft_to_library_query(draft).hasMetadata).toBeNull();

    draft.pendingKind = "review";
    expect(draft_to_library_query(draft).pendingKind).toBe("review");
    const counts_query = draft_to_pending_counts_query(draft);
    expect(counts_query.pendingKind).toBeNull();
    expect(counts_query.page).toBeNull();
  });

  it("reports empty-state messages for filter vs empty library", () => {
    expect(library_empty_message(0, false)).toBe("尚無檔案，請先掃描目錄");
    expect(library_empty_message(0, true)).toContain("沒有符合目前篩選條件");
    expect(library_empty_message(0, true, "all")).toContain("待處理");
    expect(library_empty_message(3, true)).toBeNull();
  });

  it("computes total pages and toggles tag ids", () => {
    expect(library_total_pages(0, 40)).toBe(1);
    expect(library_total_pages(41, 40)).toBe(2);
    expect(toggle_tag_id([1, 2], 2)).toEqual([1]);
    expect(toggle_tag_id([1], 3)).toEqual([1, 3]);
  });

  it("marks filters active when any condition is set", () => {
    const draft = default_library_filter_draft();
    draft.tagIds = [9];
    expect(library_filters_active(draft)).toBe(true);
    const pending = default_library_filter_draft();
    pending.pendingKind = "all";
    expect(library_filters_active(pending)).toBe(true);
  });

  it("formats pending chips for zero and active states", () => {
    expect(library_pending_kind_options).toHaveLength(7);
    expect(library_pending_chip_label("待複核", 0)).toBe("待複核（0）");
    expect(library_pending_chip_label("待複核", 3)).toBe("待複核（3）");
    expect(library_pending_chip_class(false, 0)).toContain("text-gray-400");
    expect(library_pending_chip_class(true, 0)).toContain("bg-slate-800");
    expect(empty_library_pending_counts().all).toBe(0);
  });

  it("stale response does not overwrite newer one", () => {
    let latest = 0;
    const first = next_library_request_id(latest);
    latest = first;
    const second = next_library_request_id(latest);
    latest = second;
    expect(should_apply_library_response(first, latest)).toBe(false);
    expect(should_apply_library_response(second, latest)).toBe(true);
  });

  it("scan refresh finishing during loadFiles leaves loading false", () => {
    let gate: LibraryRequestGate = { latest_id: 0, loading: false };
    const load = begin_library_request(gate, true);
    gate = load.gate;
    expect(gate.loading).toBe(true);

    const scan = begin_library_request(gate, false);
    gate = scan.gate;
    expect(gate.latest_id).toBe(scan.request_id);

    const after_scan = finish_library_request_success(gate, scan.request_id);
    expect(after_scan).not.toBeNull();
    expect(after_scan!.loading).toBe(false);

    expect(finish_library_request_success(after_scan!, load.request_id)).toBeNull();
    expect(after_scan!.loading).toBe(false);

    const failed_scan_gate: LibraryRequestGate = {
      latest_id: 3,
      loading: true,
    };
    const after_fail = finish_library_request_failure(failed_scan_gate, 3);
    expect(after_fail).not.toBeNull();
    expect(after_fail!.loading).toBe(false);
  });

  it("refreshes library only when pipeline reports done", () => {
    expect(should_refresh_library_on_pipeline_progress("done", "ok")).toBe(true);
    expect(
      should_refresh_library_on_pipeline_progress("done", "completed_with_errors")
    ).toBe(true);
    expect(should_refresh_library_on_pipeline_progress("preview", "ok")).toBe(
      false
    );
    expect(should_refresh_library_on_pipeline_progress("scrape", "ok")).toBe(
      false
    );
    expect(should_refresh_library_on_pipeline_progress("move", "started")).toBe(
      false
    );
  });

  it("refreshes library when scan cover batch finishes", () => {
    expect(should_refresh_library_on_scan_cover_progress("finished")).toBe(
      true
    );
    expect(should_refresh_library_on_scan_cover_progress("failed")).toBe(true);
    expect(should_refresh_library_on_scan_cover_progress("started")).toBe(
      false
    );
    expect(should_refresh_library_on_scan_cover_progress("progress")).toBe(
      false
    );
  });

  it("pipeline refresh uses request id gate like scan refresh", () => {
    let gate: LibraryRequestGate = { latest_id: 0, loading: false };
    const load = begin_library_request(gate, true);
    gate = load.gate;

    const pipeline = begin_library_request(gate, false);
    gate = pipeline.gate;
    expect(
      should_refresh_library_on_pipeline_progress("done", "ok")
    ).toBe(true);

    const after_pipeline = finish_library_request_success(
      gate,
      pipeline.request_id
    );
    expect(after_pipeline).not.toBeNull();
    expect(after_pipeline!.loading).toBe(false);
    expect(
      finish_library_request_success(after_pipeline!, load.request_id)
    ).toBeNull();
  });
});
