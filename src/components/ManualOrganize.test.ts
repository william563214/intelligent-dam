import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata, MetadataMergePending } from "../types";
import { flush, h, mount } from "../test/domRender";

const getAllFiles = vi.fn();
const listMetadataMergePending = vi.fn();
const listFieldProvenance = vi.fn();
const getScrapeChoicePending = vi.fn();
const resolveMetadataMergePending = vi.fn();
const lockMetadataField = vi.fn();
const unlockMetadataField = vi.fn();
const undoMetadataChangeBatchForFile = vi.fn();
const updateFileMetadata = vi.fn();
const scrapeFile = vi.fn();
const applyScrapeCandidate = vi.fn();
const generatePreview = vi.fn();

vi.mock("../api", () => ({
  getAllFiles: () => getAllFiles(),
  listMetadataMergePending: (fileId?: number | null) =>
    listMetadataMergePending(fileId),
  listFieldProvenance: (fileId: number) => listFieldProvenance(fileId),
  getScrapeChoicePending: (fileId: number) => getScrapeChoicePending(fileId),
  resolveMetadataMergePending: (
    fileId: number,
    field: string,
    action: string
  ) => resolveMetadataMergePending(fileId, field, action),
  lockMetadataField: (fileId: number, field: string) =>
    lockMetadataField(fileId, field),
  unlockMetadataField: (fileId: number, field: string) =>
    unlockMetadataField(fileId, field),
  undoMetadataChangeBatchForFile: (fileId: number) =>
    undoMetadataChangeBatchForFile(fileId),
  updateFileMetadata,
  scrapeFile,
  applyScrapeCandidate,
  generatePreview,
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

function sample_pending(
  id: number,
  fileId: number,
  field: string
): MetadataMergePending {
  return {
    id,
    fileId,
    field,
    currentValue: "Old",
    proposedValue: "New",
    proposedSource: "avdc",
    defaultAction: "keep",
    scrapeRoundId: "r1",
    createdAt: "t",
  };
}

describe("ManualOrganize", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    getAllFiles.mockReset();
    listMetadataMergePending.mockReset();
    listFieldProvenance.mockReset();
    getScrapeChoicePending.mockReset();
    resolveMetadataMergePending.mockReset();
    lockMetadataField.mockReset();
    unlockMetadataField.mockReset();
    undoMetadataChangeBatchForFile.mockReset();
    getAllFiles.mockResolvedValue([
      sample_file(1, "Alpha"),
      sample_file(2, "Beta"),
    ]);
    listMetadataMergePending.mockImplementation(async (fileId?: number | null) => {
      if (fileId == null) {
        return [
          sample_pending(10, 1, "title"),
          sample_pending(11, 1, "studio"),
          sample_pending(12, 2, "tags"),
        ];
      }
      return [
        sample_pending(10, 1, "title"),
        sample_pending(11, 1, "studio"),
      ].filter((p) => p.fileId === fileId);
    });
    listFieldProvenance.mockResolvedValue([]);
    getScrapeChoicePending.mockResolvedValue(null);
  });

  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("loads files and shows pending badges on list and header", async () => {
    const { default: ManualOrganize } = await import("./ManualOrganize");
    const { el, unmount } = await mount(h(ManualOrganize));
    await flush();
    await flush();

    expect(getAllFiles).toHaveBeenCalled();
    expect(listMetadataMergePending).toHaveBeenCalledWith(null);
    expect(el.textContent).toContain("手動整理");
    expect(el.textContent).toContain("待複核 3");
    expect(el.textContent).toContain("Alpha");
    expect(el.textContent).toContain("Beta");
    expect(el.textContent).toContain("待複核 2");
    expect(el.textContent).toContain("待複核 1");
    expect(el.textContent).toContain("請選擇一個檔案進行編輯");
    await unmount();
  });

  it("selects a file and shows MetadataEditorPanel review controls", async () => {
    const { default: ManualOrganize } = await import("./ManualOrganize");
    const { el, unmount } = await mount(h(ManualOrganize));
    await flush();
    await flush();

    const row = Array.from(el.querySelectorAll(".cursor-pointer")).find(
      (node) => (node.textContent || "").includes("Alpha")
    );
    expect(row).toBeTruthy();
    await act(async () => {
      row!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flush();
    await flush();
    await flush();

    expect(el.textContent).toContain("編輯元資料");
    expect(el.textContent).toContain("元資料複核");
    expect(el.textContent).toContain("標題");
    expect(el.textContent).toContain("製片");
    expect(el.textContent).toContain("採用建議");
    expect(el.textContent).toContain("還原本檔上一批");
    expect(listMetadataMergePending).toHaveBeenCalledWith(1);
    await unmount();
  });

  it("shows empty state when library has no files", async () => {
    getAllFiles.mockResolvedValueOnce([]);
    listMetadataMergePending.mockResolvedValueOnce([]);
    const { default: ManualOrganize } = await import("./ManualOrganize");
    const { el, unmount } = await mount(h(ManualOrganize));
    await flush();
    await flush();
    expect(el.textContent).toContain("請選擇一個檔案進行編輯");
    expect(el.textContent).not.toContain("待複核");
    await unmount();
  });
});
