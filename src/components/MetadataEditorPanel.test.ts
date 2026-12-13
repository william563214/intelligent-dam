import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata, MetadataMergePending, ScrapeCandidate } from "../types";
import { flush, h, mount } from "../test/domRender";
import { pending_stale_message } from "../utils/metadataMergeReview";

const scrapeFile = vi.fn();
const listMetadataMergePending = vi.fn();
const listFieldProvenance = vi.fn();
const getScrapeChoicePending = vi.fn();
const resolveMetadataMergePending = vi.fn();

vi.mock("../api", () => ({
  scrapeFile,
  applyScrapeCandidate: vi.fn(),
  generatePreview: vi.fn(),
  getScrapeChoicePending,
  listFieldProvenance,
  listMetadataMergePending,
  lockMetadataField: vi.fn(),
  unlockMetadataField: vi.fn(),
  resolveMetadataMergePending,
  undoMetadataChangeBatchForFile: vi.fn(),
  updateFileMetadata: vi.fn(),
}));

function sample_file(id: number, title: string): FileWithMetadata {
  return {
    file: {
      id,
      path: `C:/videos/${id}.mp4`,
      size: 10,
      created_at: "2024-01-01",
      phash: null,
      status: "ready",
    },
    metadata: {
      file_id: id,
      title,
      studio: null,
      release_date: null,
      summary: null,
      cover_image: null,
      sprite_sheet_path: null,
      source_type: null,
    },
    tags: [],
    sourceIds: [],
  };
}

const candidate: ScrapeCandidate = {
  sourceId: "scenes/a",
  performers: ["Ada"],
  kind: "scenes",
  title: "Pick Me",
  date: "2024-01-02",
  studio: "Demo",
  thumbnailUrl: null,
};

const pending_title: MetadataMergePending = {
  id: 7,
  fileId: 5,
  field: "title",
  currentValue: "Before",
  proposedValue: "Adopted",
  proposedSource: "avdc",
  defaultAction: "keep",
  scrapeRoundId: "r-stale",
  createdAt: "t",
};

describe("MetadataEditorPanel B1", () => {
  beforeEach(() => {
    scrapeFile.mockReset();
    listMetadataMergePending.mockReset();
    listFieldProvenance.mockReset();
    getScrapeChoicePending.mockReset();
    resolveMetadataMergePending.mockReset();
    listMetadataMergePending.mockResolvedValue([]);
    listFieldProvenance.mockResolvedValue([]);
    getScrapeChoicePending.mockResolvedValue(null);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("keeps scrape candidates after same-id reload (B1)", async () => {
    const initial = sample_file(5, "Before");
    const reloaded = sample_file(5, "After");
    scrapeFile.mockResolvedValue({
      success: false,
      metadata: null,
      tags: null,
      error: null,
      needs_choice: true,
      candidates: [candidate],
    });

    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const reloadFile = vi.fn(async () => reloaded);
    const { el, root, unmount } = await mount(
      h(MetadataEditorPanel, {
        file: initial,
        reloadFile,
      })
    );
    await flush();

    const scrape_btn = Array.from(el.querySelectorAll("button")).find((b) =>
      (b.textContent || "").includes("網路刮削")
    );
    expect(scrape_btn).toBeTruthy();
    await act(async () => {
      scrape_btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await Promise.resolve();
    });
    await flush();
    await flush();

    expect(el.textContent).toContain("選擇刮削結果");
    expect(el.textContent).toContain("Pick Me");

    // Parent re-renders with a new object identity for the same id
    await act(async () => {
      root.render(
        h(MetadataEditorPanel, {
          file: reloaded,
          reloadFile,
        })
      );
    });
    await flush();

    expect(el.textContent).toContain("選擇刮削結果");
    expect(el.textContent).toContain("Pick Me");

    await unmount();
  });

  it("shows friendly Chinese tip and reloads when adopt hits pending is stale", async () => {
    const initial = sample_file(5, "Before");
    const reloaded = sample_file(5, "Drifted");
    listMetadataMergePending
      .mockResolvedValueOnce([pending_title])
      .mockResolvedValue([]);
    resolveMetadataMergePending.mockRejectedValue(
      new Error(
        "Failed to resolve merge pending: Invalid parameter name: pending is stale"
      )
    );
    const alertSpy = vi.spyOn(window, "alert").mockImplementation(() => {});
    vi.spyOn(window, "confirm").mockReturnValue(true);

    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const reloadFile = vi.fn(async () => reloaded);
    const { el, unmount } = await mount(
      h(MetadataEditorPanel, {
        file: initial,
        reloadFile,
      })
    );
    await flush();
    await flush();

    expect(el.textContent).toContain("元資料複核");
    const adopt_btn = Array.from(el.querySelectorAll("button")).find((b) =>
      (b.textContent || "").includes("採用建議")
    );
    expect(adopt_btn).toBeTruthy();

    await act(async () => {
      adopt_btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await Promise.resolve();
    });
    await flush();
    await flush();

    expect(resolveMetadataMergePending).toHaveBeenCalledWith(5, "title", "adopt");
    expect(reloadFile).toHaveBeenCalledWith(5);
    expect(alertSpy).toHaveBeenCalledWith(pending_stale_message());
    expect(alertSpy.mock.calls[0][0].toLowerCase()).not.toContain(
      "pending is stale"
    );
    expect(el.textContent).toContain("過期");
    expect(el.textContent).toContain("重新載入");

    await unmount();
  });
});
