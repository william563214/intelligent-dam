import { act } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flush, h, mount } from "../test/domRender";
import { notify_library_changed } from "../utils/libraryChanged";

const api = vi.hoisted(() => ({
  getSettings: vi.fn(),
  saveSettings: vi.fn(),
  resetBrokenSettings: vi.fn(),
  startWatcher: vi.fn(),
  answerWaitingVideos: vi.fn(),
  createDatabaseBackup: vi.fn(),
  restoreDatabaseBackup: vi.fn(),
  takeLinkNotices: vi.fn(async (): Promise<object[]> => []),
  testConnectivity: vi.fn(),
  scanMultipleDirectories: vi.fn(),
  checkMissingFiles: vi.fn(),
  cleanupMissingFiles: vi.fn(),
  checkFFmpegAvailable: vi.fn(async () => true),
  getWatcherStatus: vi.fn(async () => ({
    running: false,
    watchedPaths: [] as string[],
    problem: null as string | null,
    waiting: 0,
  })),
  getTaskQueueStatus: vi.fn(async (): Promise<object | null> => null),
  retryTask: vi.fn(),
  listDuplicateTombstones: vi.fn(async () => []),
  getBackupDir: vi.fn(async () => "C:/backups"),
  listDatabaseBackups: vi.fn(async (): Promise<object[]> => []),
  queryCodecDistribution: vi.fn(async () => ({
    videoCodecs: [],
    audioCodecs: [],
    containers: [],
  })),
  getAiConnection: vi.fn(async () => null),
  listAiTagBatches: vi.fn(async () => []),
  // Asked a moment after the page opens, so a missing one fails only on a busy computer
  testNumberRules: vi.fn(async () => ({ errors: [], number: null, rule: null })),
}));

vi.mock("../api", () => api);
const heard = vi.hoisted(
  () => new Map<string, (event: { payload: unknown }) => void>()
);
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (e: { payload: unknown }) => void) => {
    heard.set(name, handler);
    return () => {};
  },
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

const on_disk = {
  scanDirectories: ["C:/videos"],
  avdcPath: "C:/avdc.py",
  backupDir: "C:/backups",
  scanExcludePatterns: [".part"],
  followCheckDaily: false,
  watchOnStartup: true,
  hasStashdbApiKey: true,
  hasTheporndbApiToken: true,
};

describe("Settings buttons that save on their own", () => {
  let el: HTMLElement;
  let unmount: () => Promise<void>;

  const section = (name: string) =>
    el.querySelector(`[data-section="${name}"]`) as HTMLElement;
  const settle = async () => {
    for (let i = 0; i < 5; i++) await flush();
  };
  const press = async (name: string, text: string) => {
    const target = Array.from(section(name).querySelectorAll("button")).find(
      (node) => (node.textContent || "").includes(text)
    );
    expect(target, `${name}: ${text}`).toBeTruthy();
    await act(async () => {
      target!.click();
    });
    await settle();
  };
  const type_into = async (
    field: HTMLInputElement | HTMLTextAreaElement,
    value: string
  ) => {
    await act(async () => {
      Object.getOwnPropertyDescriptor(
        Object.getPrototypeOf(field),
        "value"
      )!.set!.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };
  const saved = () => api.saveSettings.mock.lastCall![0];

  beforeEach(async () => {
    localStorage.clear();
    api.getSettings.mockReset().mockResolvedValue(on_disk);
    api.saveSettings.mockReset().mockResolvedValue(undefined);
    api.startWatcher
      .mockReset()
      .mockResolvedValue({ running: true, watchedPaths: [] });
    api.createDatabaseBackup
      .mockReset()
      .mockResolvedValue({ fileName: "a.db", sizeBytes: 1 });
    api.testConnectivity.mockReset().mockRejectedValue(new Error("offline"));
    api.scanMultipleDirectories
      .mockReset()
      .mockResolvedValue({ imported_count: 0 });
    vi.spyOn(window, "alert").mockImplementation(() => {});
    vi.spyOn(window, "confirm").mockReturnValue(true);

    const { default: Settings } = await import("./Settings");
    ({ el, unmount } = await mount(h(Settings)));
    await settle();
    // Two edits the user has not saved: AI access and the daily check
    for (const name of ["AI 接口", "新作檢查"]) {
      await act(async () => {
        (
          section(name).querySelector("input[type=checkbox]") as HTMLElement
        ).click();
      });
    }
  });

  afterEach(async () => {
    await unmount();
    vi.restoreAllMocks();
  });

  it.each([
    ["備份與還原", "立即備份"],
    ["目錄監控", "開始監控"],
    ["連線測試", "測試 FFmpeg"],
    ["掃描與產生", "掃描 1 個目錄"],
    ["刮削來源", "清除金鑰"],
  ])("%s: %s leaves other unsaved edits alone", async (name, text) => {
    await press(name, text);
    expect(api.saveSettings).toHaveBeenCalledTimes(1);
    expect(saved()).toMatchObject({
      aiAccessEnabled: false,
      followCheckDaily: false,
      watchOnStartup: true,
      scanDirectories: ["C:/videos"],
      avdcPath: "C:/avdc.py",
    });
    const still_checked = section("AI 接口").querySelector(
      "input[type=checkbox]"
    ) as HTMLInputElement;
    expect(still_checked.checked).toBe(true);
  });

  it("offers error reports only when this build can send them", async () => {
    const boxes = () =>
      section("日誌").querySelectorAll<HTMLInputElement>("input[type=checkbox]");
    expect(boxes()).toHaveLength(1);
    await unmount();

    api.getSettings.mockResolvedValue({
      ...on_disk,
      errorReportsAvailable: true,
    });
    const { default: Settings } = await import("./Settings");
    ({ el, unmount } = await mount(h(Settings)));
    await settle();
    expect(boxes()).toHaveLength(2);
    expect(boxes()[1].checked).toBe(false);
    await act(async () => boxes()[1].click());
    const save = Array.from(el.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("儲存設定")
    )!;
    await act(async () => save.click());
    await settle();
    expect(saved().errorReportsEnabled).toBe(true);
  });

  it("shows why a scan or clearing a key failed", async () => {
    api.scanMultipleDirectories.mockRejectedValue("磁碟離線");
    await press("掃描與產生", "掃描 1 個目錄");
    expect(section("掃描與產生").textContent).toContain("掃描失敗: 磁碟離線");
    api.saveSettings.mockRejectedValue("磁碟已滿");
    await press("刮削來源", "清除金鑰");
    expect(window.alert).toHaveBeenLastCalledWith("清除失敗: 磁碟已滿");
  });

  it("says how much a scan could not read", async () => {
    api.scanMultipleDirectories.mockResolvedValue({
      imported_count: 3,
      unreadable_count: 2,
    });
    await press("掃描與產生", "掃描 1 個目錄");
    expect(section("掃描與產生").textContent).toContain(
      "成功匯入 3 個檔案。有 2 個位置讀不到"
    );
  });

  it("says what a cleanup of missing files left out", async () => {
    api.checkMissingFiles.mockResolvedValue({
      missingWithPersonalData: [],
      missingWithoutPersonalData: [],
      orphanCache: [],
      summary: {
        missingWithPersonalDataCount: 0,
        missingWithoutPersonalDataCount: 4,
        orphanCacheCount: 1,
        orphanCacheBytes: 1,
      },
    });
    api.cleanupMissingFiles.mockResolvedValue({
      markedMissingCount: 0,
      deletedRowCount: 0,
      deletedOrphanCacheCount: 0,
      deletedOrphanCacheBytes: 0,
      skippedPersonalDataRowCount: 0,
      skippedOfflineRowCount: 4,
      orphanCacheSkippedBusy: true,
    });
    await press("消失檔案", "檢查消失檔案");
    await press("消失檔案", "確認後清理");
    const text = section("消失檔案").textContent;
    expect(text).toContain("磁碟離線略過 4 筆");
    expect(text).toContain("有工作正在執行，這次沒有清快取");
  });

  it("warns when the StashDB key would travel in the clear", async () => {
    const url = section("刮削來源").querySelector(
      'input[placeholder="https://stashdb.org/graphql"]'
    ) as HTMLInputElement;
    await type_into(url, "http://box.example");
    expect(section("刮削來源").textContent).toContain(
      "StashDB URL 未使用 https"
    );
    await type_into(url, "https://box.example");
    expect(section("刮削來源").textContent).not.toContain(
      "StashDB URL 未使用 https"
    );
  });

  it("starting the watcher applies the exclude rules on screen", async () => {
    const excludes = Array.from(el.querySelectorAll("textarea")).find((node) =>
      node.value.includes(".part")
    )!;
    await type_into(excludes, ".part\n.tmp");
    await press("目錄監控", "開始監控");
    expect(saved().scanExcludePatterns).toEqual([".part", ".tmp"]);
  });

  it("testing connections uses the path on screen", async () => {
    const path = Array.from(
      section("刮削來源").querySelectorAll("input")
    ).find((node) => node.value === "C:/avdc.py")!;
    await type_into(path, "D:/new.py");
    await press("連線測試", "測試 FFmpeg");
    expect(saved()).toMatchObject({
      avdcPath: "D:/new.py",
      aiAccessEnabled: false,
    });
  });

  it("progress in the background does not bring back edits given up", async () => {
    const { confirm_discard_changes, has_unsaved_changes } = await import(
      "../utils/unsavedChanges"
    );
    api.scanMultipleDirectories.mockReturnValue(new Promise(() => {}));
    await press("掃描與產生", "掃描 1 個目錄");
    expect(has_unsaved_changes()).toBe(true);
    expect(await confirm_discard_changes()).toBe(true);
    await act(async () =>
      heard.get("scan-phash-progress")!({
        payload: { completed: 1, total: 9, phase: "computing" },
      })
    );
    expect(section("掃描與產生").textContent, "drawn again").toContain("1/9");
    expect(has_unsaved_changes()).toBe(false);
  });

  it("knows which edits are still unsaved", async () => {
    const { has_unsaved_changes } = await import("../utils/unsavedChanges");
    expect(has_unsaved_changes(), "two boxes ticked").toBe(true);
    const toggle = async (name: string) =>
      act(async () =>
        section(name)
          .querySelector<HTMLInputElement>("input[type=checkbox]")!
          .click()
      );
    await toggle("AI 接口");
    await toggle("新作檢查");
    expect(has_unsaved_changes(), "put back").toBe(false);

    const excludes = Array.from(el.querySelectorAll("textarea")).find((node) =>
      node.value.includes(".part")
    )!;
    await type_into(excludes, ".part\n.tmp");
    expect(has_unsaved_changes(), "exclude rules").toBe(true);
    await press("目錄監控", "開始監控");
    expect(has_unsaved_changes(), "saved by that button").toBe(false);

    await toggle("AI 接口");
    await press("目錄監控", "開始監控");
    expect(has_unsaved_changes(), "not saved by that button").toBe(true);
    api.saveSettings.mockRejectedValueOnce("磁碟已滿");
    const save = Array.from(el.querySelectorAll("button")).find(
      (node) => node.textContent === "儲存設定"
    )!;
    await act(async () => save.click());
    await settle();
    expect(has_unsaved_changes(), "save failed").toBe(true);
    await act(async () => save.click());
    await settle();
    expect(has_unsaved_changes(), "saved").toBe(false);
  });

  it("reads the queue once for a burst of progress", async () => {
    const before = api.getTaskQueueStatus.mock.calls.length;
    vi.useFakeTimers();
    await act(async () => {
      for (let jobId = 0; jobId < 50; jobId++) {
        heard.get("task-queue-progress")!({
          payload: { jobId, fileId: jobId, kind: "phash", state: "succeeded" },
        });
      }
      vi.advanceTimersByTime(1000);
    });
    vi.useRealTimers();
    expect(api.getTaskQueueStatus.mock.calls.length - before).toBe(1);
  });

  it("retries the moves stopped by a reset before old failures", async () => {
    const job = (jobId: number, more: object) => ({
      jobId,
      state: "failed",
      retryable: true,
      stoppedByReset: false,
      ...more,
    });
    api.getTaskQueueStatus.mockResolvedValue({
      concurrency: 2,
      pending: 0,
      running: 0,
      failed: 4,
      succeeded: 1,
      jobs: [
        job(1, {}),
        job(2, { retryable: false }),
        job(3, { state: "succeeded" }),
        job(4, { stoppedByReset: true }),
        job(5, { stoppedByReset: true }),
      ],
    });
    vi.useFakeTimers();
    await act(async () => {
      heard.get("task-queue-progress")!({ payload: { jobId: 4, fileId: 4 } });
      vi.advanceTimersByTime(1000);
    });
    vi.useRealTimers();
    await press("目錄監控", "重試失敗任務");
    expect(api.retryTask.mock.calls.map(([id]) => id)).toEqual([4, 5, 1]);
    api.getTaskQueueStatus.mockResolvedValue(null);
  });

  const watching = {
    running: true,
    watchedPaths: ["C:/videos"],
    problem: null,
    waiting: 0,
  };
  const watcher_is = async (status: object) => {
    api.getWatcherStatus.mockResolvedValue({ ...watching, ...status });
    await act(async () => heard.get("watcher-status")!({ payload: null }));
    await settle();
  };
  const button = (text: string) =>
    Array.from(section("目錄監控").querySelectorAll("button")).find(
      (node) => node.textContent === text
    );

  it("says why a folder is not watched and lets the user try again", async () => {
    await watcher_is({});
    expect(button("開始監控")!.disabled).toBe(true);
    await watcher_is({ problem: "找不到資料夾 E:/gone" });
    expect(section("目錄監控").textContent).toContain("找不到資料夾 E:/gone");
    expect(button("開始監控")!.disabled).toBe(false);
  });

  it.each([
    ["入庫並刮削", true],
    ["不用處理", false],
  ])("old videos wait for an answer: %s", async (text, importThem) => {
    await watcher_is({});
    expect(button(text)).toBeUndefined();
    await watcher_is({ waiting: 3 });
    expect(section("目錄監控").textContent).toContain("3 部影片");
    api.answerWaitingVideos.mockResolvedValue(watching);
    await press("目錄監控", text);
    expect(api.answerWaitingVideos).toHaveBeenLastCalledWith(importThem);
    expect(button(text)).toBeUndefined();
  });

  it("counts down while old videos are taken in", async () => {
    await watcher_is({ waiting: 3 });
    api.getWatcherStatus.mockResolvedValue({ ...watching, waiting: 2 });
    await act(async () =>
      heard.get("watcher-file-detected")!({
        payload: { path: "C:/videos/a.mp4", kind: "waiting", fileId: 1 },
      })
    );
    await settle();
    expect(section("目錄監控").textContent).toContain("2 部影片");
  });

  it("a number can be cleared and typed again", async () => {
    const queue = section("目錄監控").querySelector(
      'input[type=number][max="16"]'
    ) as HTMLInputElement;
    await type_into(queue, "");
    expect(queue.value).toBe("");
    await type_into(queue, "8");
    expect(queue.value).toBe("8");
    await type_into(queue, "80");
    await act(async () => {
      queue.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
    });
    expect(queue.value, "corrected when done").toBe("16");
  });

  it("a settings file that cannot be read is reset only when asked to", async () => {
    await unmount();
    api.getSettings.mockRejectedValue("設定檔內容有誤");
    const { default: Settings } = await import("./Settings");
    ({ el, unmount } = await mount(h(Settings)));
    await settle();
    expect(el.textContent).toContain("設定檔內容有誤");
    const reset = async () => {
      await act(async () =>
        Array.from(el.querySelectorAll("button"))
          .find((node) => node.textContent?.includes("備份壞掉的設定並重設"))!
          .click()
      );
      await settle();
    };
    api.resetBrokenSettings.mockResolvedValue({
      kept: "C:/data/settings.json.bak",
      stoppedJobs: 6,
    });
    vi.mocked(window.confirm).mockReturnValue(false);
    await reset();
    expect(api.resetBrokenSettings).not.toHaveBeenCalled();

    vi.mocked(window.confirm).mockReturnValue(true);
    api.getSettings.mockResolvedValue(on_disk);
    await reset();
    expect(api.resetBrokenSettings).toHaveBeenCalledTimes(1);
    expect(el.textContent).not.toContain("載入設定失敗");
    expect(window.alert).toHaveBeenLastCalledWith(
      expect.stringMatching(/settings\.json\.bak[^]*停下 6 個[^]*先重新設定[^]*重試失敗任務/)
    );
  });

  it("a restore shows its result once and what the restored library has waiting", async () => {
    await unmount();
    const jobs = (failed: number) => ({ pending: 0, running: 0, failed, jobs: [] });
    api.getTaskQueueStatus.mockResolvedValue(jobs(7));
    api.listDatabaseBackups.mockResolvedValue([
      { fileName: "old.db", path: "C:/backups/old.db", sizeBytes: 1, modifiedAtMs: 1 },
    ]);
    const { default: Settings } = await import("./Settings");
    ({ el, unmount } = await mount(h(Settings)));
    await settle();
    expect(section("目錄監控").textContent).toContain("failed=7");
    expect(el.querySelector("[data-restore-shown]")).toBeNull();

    api.restoreDatabaseBackup.mockImplementation(async () => {
      api.getTaskQueueStatus.mockResolvedValue(jobs(0));
      return { fileName: "pre.db", sizeBytes: 1 };
    });
    await press("備份與還原", "還原");
    expect(section("備份與還原").textContent).toContain("還原完成。還原前安全備份：pre.db");
    expect(el.querySelector("[data-restore-shown]")).not.toBeNull();
    expect(section("目錄監控").textContent).toContain("failed=0");
    api.getTaskQueueStatus.mockResolvedValue(null);
    api.listDatabaseBackups.mockResolvedValue([]);
  });

  it("tells how a restore ends that was asked for before the page was opened again", async () => {
    await unmount();
    api.listDatabaseBackups.mockResolvedValue([
      { fileName: "old.db", path: "C:/backups/old.db", sizeBytes: 1, modifiedAtMs: 1 },
    ]);
    const { default: LinkNotices } = await import("./LinkNotices");
    const notices = await mount(h(LinkNotices));
    const arrive = async (ok: boolean, message: string) => {
      api.takeLinkNotices.mockResolvedValueOnce([{ ok, message, restore: true }]);
      await act(async () => heard.get("browser-link")!({ payload: null }));
      await settle();
    };
    const { default: Settings } = await import("./Settings");
    ({ el, unmount } = await mount(h(Settings)));
    await settle();

    // An ordinary failure is told by the page alone
    api.restoreDatabaseBackup.mockRejectedValueOnce("備份檔損壞");
    await press("備份與還原", "還原");
    await arrive(false, "還原失敗: 備份檔損壞");
    expect(section("備份與還原").textContent).toContain("還原失敗: 備份檔損壞");
    expect(notices.el.textContent).toBe("");

    api.restoreDatabaseBackup.mockRejectedValueOnce("已經在還原備份，請等它完成");
    await press("備份與還原", "還原");
    await arrive(true, "還原完成");
    expect(notices.el.textContent).toBe("還原完成");
    await notices.unmount();
    api.listDatabaseBackups.mockResolvedValue([]);
  });

  it("follows a library that changes while the page is open", async () => {
    await unmount();
    const { default: Settings } = await import("./Settings");
    const jobs = (failed: number) => ({ pending: 0, running: 0, failed, jobs: [] });
    api.getTaskQueueStatus.mockResolvedValue(jobs(7));
    ({ el, unmount } = await mount(h(Settings)));
    await settle();
    expect(section("目錄監控").textContent).toContain("failed=7");

    api.getTaskQueueStatus.mockResolvedValue(jobs(0));
    api.listDatabaseBackups.mockResolvedValue([
      { fileName: "pre.db", path: "C:/backups/pre.db", sizeBytes: 1, modifiedAtMs: 1 },
    ]);
    await act(async () => notify_library_changed());
    await settle();
    expect(section("目錄監控").textContent).toContain("failed=0");
    expect(section("備份與還原").textContent).toContain("pre.db");

    await unmount();
    api.listDatabaseBackups.mockClear();
    notify_library_changed();
    expect(api.listDatabaseBackups).not.toHaveBeenCalled();
    api.getTaskQueueStatus.mockResolvedValue(null);
    api.listDatabaseBackups.mockResolvedValue([]);
    ({ el, unmount } = await mount(h(Settings)));
  });

  it("the save button still saves everything", async () => {
    await act(async () => {
      section("線上字幕").querySelector("input")!.click();
      section("目錄監控")
        .querySelector<HTMLInputElement>("input[type=checkbox]")!
        .click();
    });
    await act(async () => {
      Array.from(el.querySelectorAll("button"))
        .find((node) => node.textContent === "儲存設定")!
        .click();
    });
    await settle();
    expect(saved()).toMatchObject({
      aiAccessEnabled: true,
      followCheckDaily: true,
      subtitlecatEnabled: true,
      watchOnStartup: false,
    });
  });
});
