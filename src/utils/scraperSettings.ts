import type { AppSettings, ScraperSourceSettings } from "../types";

export type scrape_source_key = "avdc" | "stashdb" | "theporndb";

export const scrape_source_labels: Record<scrape_source_key, string> = {
  avdc: "AVDC",
  stashdb: "StashDB",
  theporndb: "ThePornDB",
};

function source_settings(
  settings: AppSettings,
  key: scrape_source_key
): ScraperSourceSettings {
  switch (key) {
    case "avdc":
      return settings.avdcSource;
    case "stashdb":
      return settings.stashdbSource;
    case "theporndb":
      return settings.theporndbSource;
  }
}

function with_source(
  settings: AppSettings,
  key: scrape_source_key,
  next: ScraperSourceSettings
): AppSettings {
  switch (key) {
    case "avdc":
      return { ...settings, avdcSource: next };
    case "stashdb":
      return { ...settings, stashdbSource: next };
    case "theporndb":
      return { ...settings, theporndbSource: next };
  }
}

/** Enabled+disabled sources sorted by ascending priority then name. */
export function ordered_scrape_source_keys(
  settings: AppSettings
): scrape_source_key[] {
  const rows: { key: scrape_source_key; priority: number }[] = [
    { key: "avdc", priority: settings.avdcSource.priority },
    { key: "stashdb", priority: settings.stashdbSource.priority },
    { key: "theporndb", priority: settings.theporndbSource.priority },
  ];
  rows.sort((a, b) => a.priority - b.priority || a.key.localeCompare(b.key));
  return rows.map((row) => row.key);
}

/** Reassign priorities 1..n from an ordered key list. */
export function assign_scrape_priorities(
  settings: AppSettings,
  order: scrape_source_key[]
): AppSettings {
  let next = settings;
  order.forEach((key, index) => {
    const current = source_settings(next, key);
    next = with_source(next, key, { ...current, priority: index + 1 });
  });
  return next;
}

/** Swap a source one step up or down in the priority list. */
export function move_scrape_source(
  settings: AppSettings,
  key: scrape_source_key,
  direction: "up" | "down"
): AppSettings {
  const order = ordered_scrape_source_keys(settings);
  const index = order.indexOf(key);
  const swap_with = direction === "up" ? index - 1 : index + 1;
  if (index < 0 || swap_with < 0 || swap_with >= order.length) {
    return settings;
  }
  const next_order = [...order];
  const tmp = next_order[index];
  next_order[index] = next_order[swap_with];
  next_order[swap_with] = tmp;
  return assign_scrape_priorities(settings, next_order);
}

export function secret_status_label(configured: boolean): string {
  return configured ? "已設定" : "未設定";
}

/** User-facing warn when theporndbUrl is non-https outside loopback (#122) */
export const theporndb_insecure_url_warning =
  "ThePornDB URL 未使用 https，Bearer token 可能以明文傳送";

function is_loopback_hostname(hostname: string): boolean {
  const host = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return host === "localhost" || host === "127.0.0.1" || host === "::1";
}

/**
 * Warn when theporndbUrl scheme is not https outside loopback (#122).
 * Never include API keys or Bearer token values in the returned string.
 */
export function theporndb_url_insecure_scheme_warning(
  url: string
): string | null {
  const trimmed = url.trim();
  if (!trimmed) {
    return null;
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol.toLowerCase() === "https:") {
      return null;
    }
    if (is_loopback_hostname(parsed.hostname)) {
      return null;
    }
    return theporndb_insecure_url_warning;
  } catch {
    return null;
  }
}
