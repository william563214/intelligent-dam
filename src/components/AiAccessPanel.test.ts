import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const undoAiTagBatch = vi.fn(async (_id: number) => 2);

vi.mock("../api", () => ({
  getAiConnection: async () => ({ command: "/app/dam", args: ["--mcp", "/data"] }),
  listAiTagBatches: async () => [
    { id: 7, createdAt: "2026-12-22 00:00:00", fileCount: 2, tagNames: ["Beach"] },
  ],
  undoAiTagBatch: (id: number) => undoAiTagBatch(id),
}));

describe("AiAccessPanel", () => {
  it("shows the connection only when enabled and undoes a batch on confirm", async () => {
    const { default: AiAccessPanel } = await import("./AiAccessPanel");
    const onChange = vi.fn();
    const off = await mount(h(AiAccessPanel, { enabled: false, onChange }));
    await flush();
    expect(off.el.textContent).not.toContain("--mcp");
    await act(async () => off.el.querySelector("input")?.click());
    expect(onChange).toHaveBeenCalledWith(true);
    await off.unmount();

    const on = await mount(h(AiAccessPanel, { enabled: true, onChange }));
    await flush();
    expect(on.el.textContent).toContain("--mcp");
    const undo = Array.from(on.el.querySelectorAll("button")).find(
      (node) => node.textContent === "還原"
    );
    // As in the app, where the dialog plugin answers with a Promise
    let answer = false;
    const confirm = vi
      .spyOn(window, "confirm")
      .mockImplementation((async () => answer) as never);
    await act(async () => undo?.click());
    expect(undoAiTagBatch).not.toHaveBeenCalled();
    answer = true;
    await act(async () => undo?.click());
    await flush();
    expect(undoAiTagBatch).toHaveBeenCalledWith(7);
    confirm.mockRestore();
    await on.unmount();
  });
});
