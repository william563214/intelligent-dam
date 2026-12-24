import { describe, expect, it } from "vitest";
import type { AppSettings } from "../types";
import {
  assign_scrape_priorities,
  move_scrape_source,
  ordered_scrape_source_keys,
  secret_status_label,
  theporndb_insecure_url_warning,
  theporndb_url_insecure_scheme_warning,
} from "./scraperSettings";

const base_settings: AppSettings = {
  scanDirectories: [],
  avdcPath: "",
  stashdbUrl: "https://stashdb.org/graphql",
  stashdbApiKey: "",
  theporndbUrl: "https://api.theporndb.net",
  theporndbApiToken: "",
  avdcSource: { enabled: true, priority: 1, requestIntervalMs: 1000 },
  stashdbSource: { enabled: true, priority: 2, requestIntervalMs: 1000 },
  theporndbSource: { enabled: false, priority: 3, requestIntervalMs: 1000 },
  outputTemplate: "{{ext}}",
  organizeOutputRoot: "",
  organizeExcludePaths: [],
  nearPhashMaxDistance: 4,
  backupDir: "",
  backupRetentionCount: 10,
  backupSchedule: "off",
  lastAutoBackupAtMs: null,
  scanComputePhash: true,
  scanGenerateCover: true,
  scanGenerateSprite: true,
  thumbnailDensity: "medium",
  minFreeDiskMb: 500,
  queueConcurrency: 2,
  queueMaxAttempts: 3,
  scanExcludePatterns: [],
  scanForceRescan: false,
  defaultLibraryView: "grid",
  defaultPageSize: 40,
  logLevel: "info",
  logToFile: false,
  errorReportsEnabled: false,
  watchOnStartup: false,
  followCheckDaily: false,
  subtitlecatEnabled: false,
  numberRules: [],
  aiAccessEnabled: false,
};

describe("scraperSettings", () => {
  it("ordered_scrape_source_keys sorts by priority", () => {
    const settings: AppSettings = {
      ...base_settings,
      avdcSource: { ...base_settings.avdcSource, priority: 3 },
      stashdbSource: { ...base_settings.stashdbSource, priority: 1 },
      theporndbSource: { ...base_settings.theporndbSource, priority: 2 },
    };
    expect(ordered_scrape_source_keys(settings)).toEqual([
      "stashdb",
      "theporndb",
      "avdc",
    ]);
  });

  it("move_scrape_source reassigns contiguous priorities", () => {
    const moved = move_scrape_source(base_settings, "avdc", "down");
    expect(ordered_scrape_source_keys(moved)).toEqual([
      "stashdb",
      "avdc",
      "theporndb",
    ]);
    expect(moved.stashdbSource.priority).toBe(1);
    expect(moved.avdcSource.priority).toBe(2);
    expect(moved.theporndbSource.priority).toBe(3);
  });

  it("move_scrape_source no-ops at list edges", () => {
    expect(move_scrape_source(base_settings, "avdc", "up")).toEqual(
      base_settings
    );
    expect(move_scrape_source(base_settings, "theporndb", "down")).toEqual(
      base_settings
    );
  });

  it("assign_scrape_priorities writes 1-based ranks", () => {
    const next = assign_scrape_priorities(base_settings, [
      "theporndb",
      "avdc",
      "stashdb",
    ]);
    expect(next.theporndbSource.priority).toBe(1);
    expect(next.avdcSource.priority).toBe(2);
    expect(next.stashdbSource.priority).toBe(3);
  });

  it("secret_status_label reports configured state", () => {
    expect(secret_status_label(true)).toBe("已設定");
    expect(secret_status_label(false)).toBe("未設定");
  });

  it("theporndb_url_insecure_scheme_warning allows https", () => {
    expect(
      theporndb_url_insecure_scheme_warning("https://api.theporndb.net")
    ).toBeNull();
    expect(
      theporndb_url_insecure_scheme_warning("HTTPS://api.theporndb.net/v1")
    ).toBeNull();
    expect(theporndb_url_insecure_scheme_warning("")).toBeNull();
    expect(theporndb_url_insecure_scheme_warning("   ")).toBeNull();
  });

  it("theporndb_url_insecure_scheme_warning flags remote http", () => {
    expect(
      theporndb_url_insecure_scheme_warning("http://api.theporndb.net")
    ).toBe(theporndb_insecure_url_warning);
    expect(
      theporndb_url_insecure_scheme_warning("http://evil.example/path")
    ).toBe(theporndb_insecure_url_warning);
    expect(theporndb_url_insecure_scheme_warning("ftp://files.example")).toBe(
      theporndb_insecure_url_warning
    );
    expect(theporndb_insecure_url_warning).not.toContain("tpdb-secret");
    expect(theporndb_insecure_url_warning).not.toContain("Authorization:");
  });

  it("theporndb_url_insecure_scheme_warning allows loopback http", () => {
    expect(
      theporndb_url_insecure_scheme_warning("http://localhost:8080")
    ).toBeNull();
    expect(
      theporndb_url_insecure_scheme_warning("http://127.0.0.1/api")
    ).toBeNull();
    expect(theporndb_url_insecure_scheme_warning("http://[::1]/")).toBeNull();
  });
});
