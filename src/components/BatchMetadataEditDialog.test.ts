import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

function set_input_value(input: HTMLInputElement, value: string) {
  const proto = Object.getPrototypeOf(input) as HTMLInputElement;
  const descriptor = Object.getOwnPropertyDescriptor(proto, "value");
  descriptor?.set?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("BatchMetadataEditDialog", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    vi.spyOn(window, "confirm").mockReturnValue(true);
  });

  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("requires an active change before confirm step", async () => {
    const onSubmit = vi.fn();
    const { default: BatchMetadataEditDialog } = await import(
      "./BatchMetadataEditDialog"
    );
    const { el, unmount } = await mount(
      h(BatchMetadataEditDialog, {
        fileIds: [1, 2],
        availableTags: [{ id: 1, name: "Hot", category: "Tag" }],
        availableStudios: ["StudioA"],
        onSubmit,
        onClose: vi.fn(),
      })
    );

    await act(async () => {
      (
        el.querySelector("[data-testid=batch-edit-next]") as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(el.textContent).toContain("請至少設定一項變更");
    expect(
      el.querySelector("[data-testid=batch-edit-confirm-step]")
    ).toBeNull();
    await unmount();
  });

  it("shows impact confirmation then submits payload", async () => {
    const onSubmit = vi.fn(async () => {});
    const { default: BatchMetadataEditDialog } = await import(
      "./BatchMetadataEditDialog"
    );
    const { el, unmount } = await mount(
      h(BatchMetadataEditDialog, {
        fileIds: [10, 20],
        availableTags: [
          { id: 1, name: "Hot", category: "Tag" },
          { id: 2, name: "Ada", category: "Actor" },
        ],
        availableStudios: ["StudioA"],
        onSubmit,
        onClose: vi.fn(),
      })
    );

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=batch-edit-tags-mode-add]"
        ) as HTMLInputElement
      ).click();
    });
    await flush();
    await act(async () => {
      set_input_value(
        el.querySelector(
          "[data-testid=batch-edit-tags-input]"
        ) as HTMLInputElement,
        "Hot, New"
      );
    });
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=batch-edit-studio-mode-set]"
        ) as HTMLInputElement
      ).click();
    });
    await flush();
    await act(async () => {
      (
        el.querySelector(
          "[data-testid=batch-edit-studio-pick-StudioA]"
        ) as HTMLButtonElement
      ).click();
    });

    await act(async () => {
      (
        el.querySelector("[data-testid=batch-edit-next]") as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(
      el.querySelector("[data-testid=batch-edit-confirm-step]")
    ).toBeTruthy();
    expect(el.textContent).toContain("將套用至 2 部影片");
    expect(el.textContent).toContain("標籤：新增");
    expect(el.textContent).toContain("廠商：設定為");

    await act(async () => {
      (
        el.querySelector(
          "[data-testid=batch-edit-submit]"
        ) as HTMLButtonElement
      ).click();
    });
    await flush();
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({
        fileIds: [10, 20],
        tags: expect.objectContaining({
          mode: "add",
          names: ["Hot", "New"],
        }),
        studio: expect.objectContaining({
          mode: "set",
          value: "StudioA",
        }),
      })
    );
    await unmount();
  });
});
