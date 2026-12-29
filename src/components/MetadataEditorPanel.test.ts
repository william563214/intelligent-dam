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
const lockMetadataField = vi.fn();
const unlockMetadataField = vi.fn();
const getUndoableMetadataBatch = vi.fn();
const undoMetadataChangeBatchForFile = vi.fn();

vi.mock("../api", () => ({
  scrapeFile,
  applyScrapeCandidate: vi.fn(),
  generatePreview: vi.fn(),
  getScrapeChoicePending,
  listFieldProvenance,
  listMetadataMergePending,
  lockMetadataField: (...args: unknown[]) => lockMetadataField(...args),
  unlockMetadataField: (...args: unknown[]) => unlockMetadataField(...args),
  resolveMetadataMergePending,
  getUndoableMetadataBatch: (...args: unknown[]) => getUndoableMetadataBatch(...args),
  undoMetadataChangeBatchForFile: (...args: unknown[]) =>
    undoMetadataChangeBatchForFile(...args),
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
    lockMetadataField.mockReset();
    unlockMetadataField.mockReset();
    listMetadataMergePending.mockResolvedValue([]);
    listFieldProvenance.mockResolvedValue([]);
    getScrapeChoicePending.mockResolvedValue(null);
    lockMetadataField.mockResolvedValue(undefined);
    unlockMetadataField.mockResolvedValue(undefined);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("shows why a scrape failed", async () => {
    const alert = vi.spyOn(window, "alert").mockImplementation(() => {});
    scrapeFile.mockRejectedValue("找不到檔案");
    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const { el, unmount } = await mount(
      h(MetadataEditorPanel, { file: sample_file(5, "A"), reloadFile: vi.fn() })
    );
    await act(async () => {
      Array.from(el.querySelectorAll("button"))
        .find((b) => (b.textContent || "").includes("網路刮削"))!
        .click();
    });
    await flush();
    expect(alert).toHaveBeenCalledWith("刮削錯誤: 找不到檔案");
    await unmount();
  });

  it("says why a parked single candidate needs a look", async () => {
    getScrapeChoicePending.mockResolvedValueOnce({
      fileId: 5,
      source: "theporndb",
      candidates: [candidate],
      createdAt: "",
    });
    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const { el, unmount } = await mount(
      h(MetadataEditorPanel, { file: sample_file(5, "A"), reloadFile: vi.fn() })
    );
    await flush();
    expect(el.textContent).toContain("刮削結果的番號與檔名不同");
    expect(el.textContent).not.toContain("多筆");
    await unmount();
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

  it("asks before an undo that also restores other videos", async () => {
    const confirm = vi.spyOn(window, "confirm");
    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const { el, unmount } = await mount(
      h(MetadataEditorPanel, {
        file: sample_file(5, "Before"),
        reloadFile: async () => sample_file(5, "Before"),
      })
    );
    await flush();
    const undo = async (fileCount: number | null, answer: boolean) => {
      confirm.mockReset().mockReturnValue(Promise.resolve(answer) as never);
      undoMetadataChangeBatchForFile.mockReset().mockResolvedValue(undefined);
      getUndoableMetadataBatch
        .mockReset()
        .mockResolvedValue(fileCount && { id: 9, fileCount });
      await act(async () => {
        Array.from(el.querySelectorAll("button"))
          .find((b) => b.textContent === "還原本檔上一批")!
          .click();
      });
      await flush();
      await flush();
    };

    await undo(3, false);
    expect(confirm.mock.calls[0][0]).toContain("3 部影片");
    expect(undoMetadataChangeBatchForFile).not.toHaveBeenCalled();

    await undo(3, true);
    expect(undoMetadataChangeBatchForFile).toHaveBeenCalledWith(5, 9);
    expect(el.textContent).toContain("已還原 3 部影片");

    await undo(1, true);
    expect(confirm).not.toHaveBeenCalled();
    expect(undoMetadataChangeBatchForFile).toHaveBeenCalledWith(5, 9);

    await undo(null, true);
    expect(undoMetadataChangeBatchForFile).not.toHaveBeenCalled();
    expect(el.textContent).toContain("沒有可還原的變更");
    await unmount();
  });

  it("lock passes reloaded file to onReloaded without double provenance/pending (#141 N-a)", async () => {
    const initial = sample_file(5, "Before");
    const reloaded = sample_file(5, "After Lock");
    listFieldProvenance.mockResolvedValue([
      {
        fileId: 5,
        field: "title",
        origin: "manual",
        locked: false,
        updatedAt: "t",
      },
    ]);

    const { default: MetadataEditorPanel } = await import(
      "./MetadataEditorPanel"
    );
    const reloadFile = vi.fn(async () => reloaded);
    const onReloaded = vi.fn();
    const { el, unmount } = await mount(
      h(MetadataEditorPanel, {
        file: initial,
        reloadFile,
        onReloaded,
      })
    );
    await flush();
    await flush();

    const provenance_after_mount = listFieldProvenance.mock.calls.length;
    const pending_after_mount = listMetadataMergePending.mock.calls.length;
    expect(provenance_after_mount).toBeGreaterThanOrEqual(1);
    expect(pending_after_mount).toBeGreaterThanOrEqual(1);

    const lock_btn = Array.from(el.querySelectorAll("button")).find((b) =>
      (b.textContent || "").includes("鎖定")
    );
    expect(lock_btn).toBeTruthy();

    await act(async () => {
      lock_btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await Promise.resolve();
    });
    await flush();
    await flush();

    expect(lockMetadataField).toHaveBeenCalledWith(5, "title");
    expect(reloadFile).toHaveBeenCalledWith(5);
    expect(onReloaded).toHaveBeenCalledTimes(1);
    expect(onReloaded.mock.calls[0][0]).toBe(reloaded);

    // Parent owns file prop updates; without prop churn only mount loads once more is none
    // Lock path must not itself call refreshProvenance/pending (N-a)
    expect(listFieldProvenance.mock.calls.length).toBe(provenance_after_mount);
    expect(listMetadataMergePending.mock.calls.length).toBe(pending_after_mount);

    await unmount();
  });
});
