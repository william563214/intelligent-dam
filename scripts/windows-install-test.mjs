// Installs, starts and upgrades the Windows app the way a user does:
//   node scripts/windows-install-test.mjs <new setup.exe> <v0.1.1 setup.exe>
// It replaces the installed app and deletes its library, so it only runs on GitHub Actions.

import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";

assert(process.env.GITHUB_ACTIONS, "this deletes the app's library: only for GitHub Actions");

const [newSetup, oldSetup] = process.argv.slice(2);
const { APPDATA, LOCALAPPDATA, RUNNER_TEMP, USERPROFILE } = process.env;
const appDir = `${LOCALAPPDATA}\\Intelligent DAM`;
const dataDir = `${APPDATA}\\com.liaoweizhe.intelligent-dam`;
const database = `${dataDir}\\intelligent_dam.db`;
const debugPort = "http://127.0.0.1:9222/json";
// Shown once the library has loaded, by v0.1.1 too
const emptyLibrary = "尚無檔案，請先掃描目錄";
const newestSchema = Number(
  readFileSync("src-tauri/src/database.rs", "utf8").match(/SCHEMA_USER_VERSION: i32 = (\d+)/)[1]
);

async function until(what, check) {
  for (const end = Date.now() + 60_000; Date.now() < end; await sleep(500)) {
    const value = await check().catch(() => false);
    if (value) return value;
  }
  throw new Error(`gave up waiting for ${what}`);
}

function install(setup, programs) {
  execFileSync(setup, ["/S"]);
  for (const program of programs) {
    assert(existsSync(`${appDir}\\${program}`), `${program} was not installed`);
  }
}

/** Runs JavaScript in the app's window, through the debugging port of its WebView2 */
async function openWindow() {
  const page = await until("the app's window", async () => {
    const targets = await (await fetch(debugPort)).json();
    return targets.find((target) => target.type === "page");
  });
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await once(socket, "open");
  let lastId = 0;
  return async (expression) => {
    const id = ++lastId;
    const params = { expression, awaitPromise: true, returnByValue: true };
    socket.send(JSON.stringify({ id, method: "Runtime.evaluate", params }));
    for (;;) {
      const [{ data }] = await once(socket, "message");
      const answer = JSON.parse(data);
      if (answer.id !== id) continue;
      const { result, exceptionDetails } = answer.result;
      assert(!exceptionDetails, `${expression}\n${JSON.stringify(exceptionDetails)}`);
      return result.value;
    }
  };
}

/** Starts the app, waits until its window shows `text`, then closes it like the X button does */
async function withApp(text, use) {
  const app = spawn(`${appDir}\\intelligent-dam.exe`, {
    stdio: "inherit",
    env: { ...process.env, IDAM_SKIP_ERROR_DIALOG: "1" },
  });
  const exited = once(app, "exit").then(([code]) => code);
  const work = async () => {
    const run = await openWindow();
    let shown;
    try {
      await until(`"${text}"`, async () => {
        shown = await run("document.body.innerText");
        return shown.includes(text);
      });
    } finally {
      console.log(`The window shows: ${shown?.replace(/\s*\n\s*/g, " / ")}`);
    }
    await use?.(run);
    await sleep(5_000);
  };
  const stopped = exited.then((code) => assert.fail(`the app stopped by itself with code ${code}`));
  try {
    await Promise.race([work(), stopped]);
    execFileSync("taskkill", ["/PID", String(app.pid)]);
    assert.equal(await Promise.race([exited, sleep(30_000, "still running")]), 0);
  } finally {
    app.kill();
  }
  await until("WebView2 to stop", () => fetch(debugPort).then(() => false, () => true));
}

function library(use) {
  assert(existsSync(database), "the app made no library");
  const db = new DatabaseSync(database);
  try {
    return use(db);
  } finally {
    db.close();
  }
}

const schema = () => library((db) => db.prepare("PRAGMA user_version").get().user_version);
const videos = () =>
  library((db) =>
    db
      .prepare(
        `SELECT Files.id, path, size, status, title, studio, release_date, Tags.name AS tag
         FROM Files LEFT JOIN Metadata ON Metadata.file_id = Files.id
         LEFT JOIN FileTags ON FileTags.file_id = Files.id
         LEFT JOIN Tags ON Tags.id = tag_id ORDER BY Files.id`
      )
      .all()
  );

// Opens the debugging port. WebView2 ignores its environment variables for administrators
execFileSync("reg", [
  "add",
  "HKLM\\SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2\\AdditionalBrowserArguments",
  ...["/v", "intelligent-dam.exe", "/d", "--remote-debugging-port=9222", "/f"],
]);

console.log("== Fresh install");
install(newSetup, ["intelligent-dam.exe", "idam.exe"]);
await withApp(emptyLibrary);
assert.equal(schema(), newestSchema);
execFileSync(`${appDir}\\uninstall.exe`, ["/S"]);
await until("the uninstaller", async () => !existsSync(`${appDir}\\intelligent-dam.exe`));
for (const dir of [dataDir, `${LOCALAPPDATA}\\com.liaoweizhe.intelligent-dam`]) {
  rmSync(dir, { recursive: true, force: true, maxRetries: 20, retryDelay: 500 });
}

console.log("== Upgrade from v0.1.1");
install(oldSetup, ["intelligent-dam.exe"]);
await withApp(emptyLibrary);
const oldSchema = schema();
assert(oldSchema < newestSchema, "nothing to upgrade");
const folder = `${USERPROFILE}\\Videos\\片庫`;
const [readOnly, kept, duplicate] = ["海邊.mp4", "kept.mp4", "idam-duplicate.mp4"].map(
  (name) => `${folder}\\${name}`
);
mkdirSync(folder, { recursive: true });
for (const path of [readOnly, kept, duplicate]) writeFileSync(path, "video");
chmodSync(readOnly, 0o444);
library((db) => {
  const add = db.prepare("INSERT INTO Files (id, path, size, status) VALUES (?, ?, 5, ?)");
  add.run(1, readOnly, "ready");
  add.run(2, kept, "ready");
  add.run(3, duplicate, "suspected_duplicate");
  db.exec(`
    INSERT INTO SuspectedDuplicates (file_id, keeper_id, distance) VALUES (3, 2, 1);
    INSERT INTO Metadata (file_id, title, studio, release_date)
      VALUES (1, '海邊的一天', '測試片商', '2024-05-01');
    INSERT INTO Tags (id, name) VALUES (1, '旅行');
    INSERT INTO FileTags (file_id, tag_id) VALUES (1, 1);`);
});
const before = videos();
install(newSetup, ["intelligent-dam.exe", "idam.exe"]);
await withApp("海邊的一天");
assert.equal(schema(), newestSchema);
assert.deepEqual(videos(), before);
console.log(`user_version ${oldSchema} -> ${newestSchema}, ${before.length} videos kept`);

console.log("== idam");
const copiedData = `${RUNNER_TEMP}\\測試 片庫`;
cpSync(dataDir, copiedData, { recursive: true });
function idam(...args) {
  const options = { encoding: "utf8" };
  const done = spawnSync(`${appDir}\\idam.exe`, ["--data-dir", copiedData, ...args], options);
  console.log(`idam ${args.join(" ")}\n${done.stdout}${done.stderr}`);
  assert.equal(done.status, 0);
  return done.stdout;
}
assert.match(idam("search", "海邊的一天"), /共 1 部.*\n.*海邊的一天｜測試片商｜海邊\.mp4/);
assert.match(idam("health"), /共 3 部影片/);

console.log("== Read-only file to another drive, duplicate to the recycle bin");
const output = `${RUNNER_TEMP}\\整理好的影片`;
assert.notEqual(output[0], folder[0], "this needs two drives");
writeFileSync(`${dataDir}\\settings.json`, JSON.stringify({ organizeOutputRoot: output }));
await withApp("海邊的一天", async (run) => {
  // The commands behind the buttons
  const invoke = (command, args) =>
    run(`__TAURI__.core.invoke("${command}", ${JSON.stringify(args ?? {})})`);

  const { items } = await invoke("preview_batch_organize_command", { fileIds: [1] });
  const organized = await invoke("execute_batch_organize_command", { plans: items });
  console.log(organized.items);
  assert.equal(organized.moved, 1);
  assert(items[0].dstPath.startsWith(output) && existsSync(items[0].dstPath));
  assert(!existsSync(readOnly), "the original is still there");

  const [{ keeper, suspect }] = (await invoke("duplicate_report_command")).pairs;
  await invoke("reclaim_duplicate_command", {
    keepId: keeper.file.id,
    keepSeen: keeper.disk,
    removeId: suspect.file.id,
    removeSeen: suspect.disk,
  });
  assert(existsSync(kept) && !existsSync(duplicate));
  const list = "(New-Object -ComObject Shell.Application).NameSpace(10).Items() | % Name";
  const recycled = execFileSync("powershell", ["-NoProfile", "-Command", list], { encoding: "utf8" });
  console.log(`In the recycle bin: ${recycled}`);
  assert(recycled.includes("idam-duplicate"), "deleted instead of recycled");
});

console.log("== Passed");
