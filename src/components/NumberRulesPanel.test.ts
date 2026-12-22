// @vitest-environment happy-dom
import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { NumberRule } from "../types";
import { h, mount } from "../test/domRender";

const testNumberRules = vi.fn();
vi.mock("../api", () => ({
  testNumberRules: (...args: unknown[]) => testNumberRules(...args),
}));

async function show(rules: NumberRule[]) {
  const onChange = vi.fn();
  const { default: NumberRulesPanel } = await import("./NumberRulesPanel");
  const view = await mount(h(NumberRulesPanel, { rules, onChange }));
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 250));
  });
  const click = async (text: string, nth = 0) => {
    const button = Array.from(view.el.querySelectorAll("button")).filter(
      (b) => b.textContent === text
    )[nth];
    await act(async () => button.click());
  };
  return { ...view, onChange, click };
}

describe("NumberRulesPanel", () => {
  afterEach(() => vi.clearAllMocks());

  it("adds, reorders and removes rules", async () => {
    testNumberRules.mockResolvedValue({ errors: [], number: null, rule: null });
    const a = { pattern: "A", format: "" };
    const b = { pattern: "B", format: "" };
    const { onChange, click, unmount } = await show([a, b]);
    await click("新增規則");
    expect(onChange).toHaveBeenLastCalledWith([
      a,
      b,
      { pattern: "", format: "" },
    ]);
    await click("上移", 1);
    expect(onChange).toHaveBeenLastCalledWith([b, a]);
    await click("移除", 0);
    expect(onChange).toHaveBeenLastCalledWith([b]);
    await unmount();
  });

  it("shows which rule is broken", async () => {
    testNumberRules.mockResolvedValue({
      errors: [null, "規則不可空白"],
      number: null,
      rule: null,
    });
    const { el, unmount } = await show([
      { pattern: "A", format: "" },
      { pattern: "", format: "" },
    ]);
    const alerts = el.querySelectorAll("[role=alert]");
    expect(alerts).toHaveLength(1);
    expect(alerts[0].textContent).toContain("規則不可空白");
    await unmount();
  });
});
