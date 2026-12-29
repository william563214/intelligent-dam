import { describe, expect, it } from "vitest";
import type { ScrapeCandidate } from "../types";
import {
  candidate_source_badge,
  format_candidate_label,
  format_candidate_performers,
  scrape_result_needs_choice,
} from "./scrapeCandidatePicker";

const sample = (partial: Partial<ScrapeCandidate>): ScrapeCandidate => ({
  sourceId: "scenes/a",
  performers: [],
  kind: "scenes",
  ...partial,
});

describe("scrapeCandidatePicker", () => {
  it("formats label with title date studio", () => {
    expect(
      format_candidate_label(
        sample({
          title: "Beach",
          date: "2024-01-02",
          studio: "Demo",
        })
      )
    ).toBe("Beach · 2024-01-02 · Demo");
  });

  it("falls back when title missing", () => {
    expect(format_candidate_label(sample({ title: "  " }))).toContain("無標題");
  });

  it("joins performers", () => {
    expect(
      format_candidate_performers(
        sample({ performers: [" Ada ", "", "Bea"] })
      )
    ).toBe("Ada, Bea");
    expect(format_candidate_performers(sample({ performers: [] }))).toBe("");
  });

  it("detects needs_choice from flag or multi candidates", () => {
    expect(scrape_result_needs_choice({ needs_choice: true })).toBe(true);
    expect(
      scrape_result_needs_choice({
        candidates: [sample({ sourceId: "1" }), sample({ sourceId: "2" })],
      })
    ).toBe(true);
    expect(
      scrape_result_needs_choice({
        candidates: [sample({ sourceId: "1" })],
      })
    ).toBe(false);
  });

  it("maps kind badge", () => {
    expect(candidate_source_badge(sample({ kind: "jav" }))).toBe("JAV");
    expect(candidate_source_badge(sample({ kind: "scenes" }))).toBe("Scene");
    expect(candidate_source_badge(sample({ kind: "stashdb" }))).toBe("StashDB");
  });
});
