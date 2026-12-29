import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileWithMetadata, MetadataMergePending } from "../types";
import { flush, h, mount } from "../test/domRender";

const getAllFiles = vi.fn();
const getFileDetail = vi.fn();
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
  getFileDetail: (fileId: number) => getFileDetail(fileId),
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
    getFileDetail
      .mockReset()
      .mockImplementation(async (id: number) =>
        sample_file(id, id === 1 ? "Alpha" : "Beta")
      );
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

    const row = Array.from(el.querySelectorAll("button")).find(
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

  const button = (el: HTMLElement, text: string) =>
    Array.from(el.querySelectorAll("button")).find((node) =>
      (node.textContent || "").includes(text)
    )!;
  const press = async (el: HTMLElement, text: string) => {
    await act(async () => {
      button(el, text).click();
    });
    await flush();
    await flush();
    await flush();
  };
  const title_input = (el: HTMLElement) =>
    el.querySelector("input[type=text]") as HTMLInputElement;
  const type_title = async (el: HTMLElement, value: string) => {
    await act(async () => {
      Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value"
      )!.set!.call(title_input(el), value);
      title_input(el).dispatchEvent(new Event("input", { bubbles: true }));
    });
  };
  const open_alpha = async () => {
    const { default: ManualOrganize } = await import("./ManualOrganize");
    const mounted = await mount(h(ManualOrganize));
    await flush();
    await press(mounted.el, "Alpha");
    return mounted;
  };

  it("saves only the edited field over what the library holds now", async () => {
    updateFileMetadata.mockReset().mockResolvedValue(undefined);
    const { el, unmount } = await open_alpha();
    await press(el, "編輯");
    await type_title(el, "New title");

    // A background scrape filled the rest after the editor opened
    const scraped = sample_file(1, "Alpha");
    Object.assign(scraped.metadata!, {
      studio: "Studio",
      summary: "Story",
      cover_image: "C:/covers/1.jpg",
    });
    getFileDetail.mockResolvedValue(scraped);
    await press(el, "儲存");

    expect(updateFileMetadata).toHaveBeenCalledWith(
      1,
      expect.objectContaining({
        title: "New title",
        studio: "Studio",
        summary: "Story",
        cover_image: "C:/covers/1.jpg",
      })
    );
    await unmount();
  });

  it("asks before another file throws away unsaved edits", async () => {
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    const { default: ManualOrganize } = await import("./ManualOrganize");
    const { el, unmount } = await mount(h(ManualOrganize));
    await flush();
    const click = async (text: string) => {
      await act(async () =>
        Array.from(el.querySelectorAll("button"))
          .find((node) => node.textContent?.includes(text))!
          .click()
      );
      await flush();
    };
    const summary = () => el.querySelector("textarea")!;
    await click("1.mp4");
    await click("編輯");
    await act(async () => {
      Object.getOwnPropertyDescriptor(
        HTMLTextAreaElement.prototype,
        "value"
      )!.set!.call(summary(), "long summary");
      summary().dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click("1.mp4");
    expect(confirm, "the same file").not.toHaveBeenCalled();
    await click("2.mp4");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(summary().value).toBe("long summary");
    answer = true;
    await click("2.mp4");
    expect(summary().value).toBe("");
    await click("1.mp4");
    expect(confirm, "nothing left to lose").toHaveBeenCalledTimes(2);
    confirm.mockRestore();
    await unmount();
  });

  it("reads only the changed file again, not the whole library", async () => {
    updateFileMetadata.mockReset().mockResolvedValue(undefined);
    const { el, unmount } = await open_alpha();
    await press(el, "編輯");
    await type_title(el, "Gamma");
    getFileDetail.mockResolvedValue(sample_file(1, "Gamma"));
    await press(el, "儲存");
    expect(getAllFiles).toHaveBeenCalledTimes(1);
    expect(button(el, "Gamma"), "the list shows the new title").toBeTruthy();
    expect(button(el, "Beta")).toBeTruthy();
    await unmount();
  });

  it("keeps unsaved edits when the same file is refreshed", async () => {
    lockMetadataField.mockResolvedValue(undefined);
    const { el, unmount } = await open_alpha();
    await press(el, "編輯");
    await type_title(el, "Half typed");
    await act(async () => {
      Array.from(el.querySelectorAll("button"))
        .find((node) => node.textContent === "鎖定")!
        .click();
    });
    await flush();
    await flush();
    await flush();

    expect(lockMetadataField).toHaveBeenCalledWith(1, "title");
    expect(title_input(el).value).toBe("Half typed");
    await press(el, "取消");
    expect(title_input(el).value).toBe("Alpha");
    await unmount();
  });

  it("stays on the file picked while an earlier save is still finishing", async () => {
    let finish_save = () => {};
    updateFileMetadata.mockReset().mockReturnValue(
      new Promise<void>((resolve) => {
        finish_save = resolve;
      })
    );
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => true) as never);
    const { el, unmount } = await open_alpha();
    await press(el, "編輯");
    await type_title(el, "New title");
    await press(el, "儲存");
    await press(el, "Beta");
    expect(confirm).toHaveBeenCalledWith(
      expect.stringContaining("儲存還沒完成")
    );
    await act(async () => {
      finish_save();
    });
    await flush();
    await flush();
    await flush();

    expect(title_input(el).value).toBe("Beta");
    expect(el.textContent).not.toContain("儲存成功");
    confirm.mockRestore();
    await unmount();
  });
});
