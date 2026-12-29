import { describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ScrapeCandidate } from "../types";
import ScrapeCandidatePicker from "./ScrapeCandidatePicker";

const sample = (partial: Partial<ScrapeCandidate>): ScrapeCandidate => ({
  sourceId: "scenes/a",
  performers: ["Ada"],
  kind: "scenes",
  title: "Beach Day",
  date: "2024-01-02",
  studio: "Demo",
  thumbnailUrl: "https://img.test/a.jpg",
  ...partial,
});

describe("ScrapeCandidatePicker", () => {
  it("renders candidate labels and action buttons", () => {
    const html = renderToStaticMarkup(
      createElement(ScrapeCandidatePicker, {
        candidates: [
          sample({ sourceId: "scenes/a", title: "One" }),
          sample({
            sourceId: "jav/b",
            kind: "jav",
            title: "SSNI-644",
            performers: ["Bea"],
          }),
        ],
        onSelect: vi.fn(),
        onCancel: vi.fn(),
      })
    );
    expect(html).toContain("選擇刮削結果");
    expect(html).toContain("One");
    expect(html).toContain("SSNI-644");
    expect(html).toContain("選用");
    expect(html).toContain("取消");
    expect(html).toContain("JAV");
    expect(html).toContain("https://img.test/a.jpg");
  });

  it("says why a single hit was not applied", () => {
    const html = renderToStaticMarkup(
      createElement(ScrapeCandidatePicker, {
        candidates: [sample({})],
        onSelect: vi.fn(),
        onCancel: vi.fn(),
      })
    );
    expect(html).toContain("番號與檔名不同");
  });
});
