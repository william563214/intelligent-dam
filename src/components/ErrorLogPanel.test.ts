import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";

const getErrorLogs = vi.fn();
const clearErrorLogs = vi.fn();

vi.mock("../api", () => ({
  getErrorLogs: (limit?: number, level?: string | null) =>
    getErrorLogs(limit, level),
  clearErrorLogs: () => clearErrorLogs(),
}));

describe("ErrorLogPanel level filter", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    getErrorLogs.mockReset();
    clearErrorLogs.mockReset();
    getErrorLogs.mockResolvedValue([
      {
        id: 1,
        createdAt: "2024-01-02 03:04:05",
        category: "scrape",
        fileId: null,
        path: null,
        message: "fail",
        detail: null,
        level: "error",
      },
    ]);
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("loads logs and refetches when level filter changes", async () => {
    const { default: ErrorLogPanel } = await import("./ErrorLogPanel");
    await mount(h(ErrorLogPanel));
    await flush();
    await flush();
    expect(getErrorLogs).toHaveBeenCalledWith(100, null);

    const select = document.querySelector(
      'select[aria-label="依等級過濾錯誤日誌"]'
    ) as HTMLSelectElement;
    expect(select).toBeTruthy();
    select.value = "warn";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    await flush();
    expect(getErrorLogs).toHaveBeenCalledWith(100, "warn");
    await flush();
    expect(document.body.textContent).toContain(
      new Date(Date.UTC(2024, 0, 2, 3, 4, 5)).toLocaleString()
    );
  });
});
