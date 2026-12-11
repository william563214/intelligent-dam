import { act } from "react";
import { describe, expect, it, vi, beforeEach } from "vitest";
import type { FileWithMetadata, ScrapeCandidate } from "../types";
import { flush, h, mount } from "../test/domRender";

const scrapeFile = vi.fn();
const listMetadataMergePending = vi.fn();
const listFieldProvenance = vi.fn();
const getScrapeChoicePending = vi.fn();

vi.mock("../api", () => ({
  scrapeFile,
  applyScrapeCandidate: vi.fn(),
  generatePreview: vi.fn(),
  getScrapeChoicePending,
  listFieldProvenance,
  listMetadataMergePending,
  lockMetadataField: vi.fn(),
  unlockMetadataField: vi.fn(),
  resolveMetadataMergePending: vi.fn(),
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

describe("MetadataEditorPanel B1", () => {
  beforeEach(() => {
    scrapeFile.mockReset();
    listMetadataMergePending.mockReset();
    listFieldProvenance.mockReset();
    getScrapeChoicePending.mockReset();
    listMetadataMergePending.mockResolvedValue([]);
    listFieldProvenance.mockResolvedValue([]);
    getScrapeChoicePending.mockResolvedValue(null);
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
});
