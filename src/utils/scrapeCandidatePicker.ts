import type { ScrapeCandidate } from "../types";

/** Format a candidate row for the minimal manual picker (#103). */
export function format_candidate_label(candidate: ScrapeCandidate): string {
  const title = (candidate.title || "").trim() || "(無標題)";
  const date = (candidate.date || "").trim();
  const studio = (candidate.studio || "").trim();
  const bits = [title];
  if (date) bits.push(date);
  if (studio) bits.push(studio);
  return bits.join(" · ");
}

export function format_candidate_performers(candidate: ScrapeCandidate): string {
  const names = (candidate.performers || [])
    .map((n) => n.trim())
    .filter(Boolean);
  return names.length > 0 ? names.join(", ") : "";
}

/** True when scrape result should open the picker instead of treating as hard failure. */
export function scrape_result_needs_choice(result: {
  needs_choice?: boolean | null;
  candidates?: ScrapeCandidate[] | null;
}): boolean {
  if (result.needs_choice) return true;
  return Array.isArray(result.candidates) && result.candidates.length > 1;
}

export function candidate_source_badge(candidate: ScrapeCandidate): string {
  const kind = (candidate.kind || "").trim().toLowerCase();
  if (kind === "stashdb") return "StashDB";
  if (kind === "jav") return "JAV";
  if (kind === "scenes" || kind === "scene") return "Scene";
  return kind || "ThePornDB";
}
