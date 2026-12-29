//! Background directory Watcher using the `notify` crate.
//!
//! # Events handled
//! - **Created** (`EventKind::Create`): new file appears under a watched tree
//! - **Moved / renamed in** (`EventKind::Modify(Name(To|Both|Any))`): file
//!   lands in a watched tree via rename or move
//! - **Data / Any modified** (`EventKind::Modify(Data|Any)`): after a
//!   held-degrade partial ingest (#54), resumed writes must re-enter the
//!   stability gate so the same path upserts final size / phash. Windows
//!   `ReadDirectoryChangesW` maps size changes to `ModifyKind::Any` (not
//!   `Data`), so both are accepted; the ingest worker still requires the path
//!   to already exist in DB with a smaller size, or to have still been growing
//!   when its wait timed out.
//! - **Folder created / moved in**: its videos are listed, since only the folder
//!   itself is reported
//!
//! # While nothing was watching
//! Every start first looks through the folders for videos that arrived meanwhile and
//! takes them like new files. What was there before the first look, was hidden by an
//! exclude rule, was in the library, or arrived in bulk is only counted: the user decides,
//! and moves such a batch through the organize preview, which can be undone.
//!
//! # Events ignored (by design for this issue)
//! - `Remove` / rename-from: left for later missing reconciliation
//! - `Access` / metadata-only modify: not ingest triggers
//! - Non-video extensions: filtered before ingest
//!
//! New video paths are enqueued on an internal channel. The worker waits for
//! write stability (no DB lock), then registers the file (short lock), emits
//! `watcher-file-detected`, and submits phash / pipeline work to the shared
//! [`TaskQueue`] (bounded concurrency, same-file serial). Destinations produced
//! by the pipeline are suppressed so recursive watch trees do not re-ingest them;
//! already-scraped library rows skip scrape on any residual events.
//! Path UNIQUE upsert + phash near-dedup (issue #11) prevent duplicate Files rows.

use crate::app_log;
use crate::database::Database;
use crate::file_stability::{
    self, stability_error_category, StabilityError, StabilityOptions, StableOutcome,
};
use crate::path_suppression::PathSuppression;
use crate::pipeline::{self, PipelineOptions};
use crate::path_template::{disk_number, normalize_db_path};
use crate::scanner::{self, ScanWalk, ScanWalkOptions, ScannedFile};
use crate::settings::{
    compile_scan_exclude_patterns, path_matches_compiled_scan_exclude, AppSettings,
};
use crate::task_queue::TaskQueue;
use anyhow::{Context, Result};
use notify::event::{Event, EventKind, ModifyKind, RenameMode};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[allow(non_upper_case_globals)]
const watcher_event_name: &str = "watcher-file-detected";

/// Asks the page to read [`WatcherStatus`] again
#[allow(non_upper_case_globals)]
pub(crate) const status_event_name: &str = "watcher-status";

/// More new videos than this at one start are not a few downloads. Moving them cannot be
/// undone in one go, so they wait for the user too
#[allow(non_upper_case_globals)]
const max_unasked_videos: usize = 50;

/// Event kind of a video that waited until the user sent it on
#[allow(non_upper_case_globals)]
const waiting_kind: &str = "waiting";

#[allow(non_upper_case_globals)]
const default_debounce_window: Duration = Duration::from_millis(750);

#[allow(non_upper_case_globals)]
const debounce_capacity: usize = 256;

#[allow(non_upper_case_globals)]
const default_settings_retry_delay: Duration = Duration::from_secs(5);

/// Tunables for ingest (stability gate + path debounce). Production uses [`Default`].
#[derive(Debug, Clone)]
pub struct WatcherOptions {
    pub stability: StabilityOptions,
    pub debounce_window: Duration,
    /// When set skips `PipelineOptions::from_env` and AppHandle settings load
    pub pipeline_override: Option<PipelineOptions>,
    /// Where the settings come from without an app (tests)
    pub settings_dir: Option<PathBuf>,
    /// Time between two looks whether broken settings can be read again
    pub settings_retry_delay: Duration,
}

impl Default for WatcherOptions {
    fn default() -> Self {
        Self {
            // Env-overridable stability tunables (IDAM_STABILITY_*)
            stability: StabilityOptions::from_env(),
            debounce_window: default_debounce_window,
            pipeline_override: None,
            settings_dir: None,
            settings_retry_delay: default_settings_retry_delay,
        }
    }
}

impl WatcherOptions {
    /// Fast debounce + short stability for notify e2e tests
    #[cfg(feature = "test-support")]
    pub fn for_tests() -> Self {
        Self {
            stability: StabilityOptions::for_watcher_e2e(),
            debounce_window: Duration::from_millis(80),
            pipeline_override: Some(PipelineOptions {
                enable_scrape: false,
                enable_move: false,
                enable_preview: false,
            }),
            settings_dir: None,
            settings_retry_delay: Duration::from_millis(200),
        }
    }
}

/// Payload emitted to the frontend when a new video is detected and registered.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherFileEvent {
    pub path: String,
    pub kind: String,
    pub file_id: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherStatus {
    pub running: bool,
    pub watched_paths: Vec<String>,
    /// Why nothing, or not every folder, is being watched
    pub problem: Option<String>,
    /// Old videos in the folders that wait for the user's decision
    pub waiting: usize,
}

#[derive(Debug, Clone)]
struct DetectedPath {
    path: PathBuf,
    kind: &'static str,
}

/// Split configured scan directories into watchable paths and those that are not there.
/// Empty strings are dropped; duplicates collapsed.
pub fn resolve_watch_paths(raw: &[String]) -> (Vec<PathBuf>, Vec<String>) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut missing = Vec::new();

    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !path.is_dir() {
            missing.push(trimmed.to_string());
            continue;
        }
        let key = canonicalize_key(&path);
        if !seen.insert(key) {
            continue;
        }
        out.push(path);
    }

    (out, missing)
}

/// Why there is nothing to watch in `missing`, or at all when none was configured
pub fn missing_folders_message(missing: &[String]) -> String {
    if missing.is_empty() {
        "尚未設定掃描目錄".into()
    } else {
        format!("找不到資料夾 {}", missing.join("、"))
    }
}

fn canonicalize_key(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Map a notify event kind to an ingest label, if we should act on it.
pub fn classify_event_kind(kind: &EventKind) -> Option<&'static str> {
    match kind {
        EventKind::Create(_) => Some("created"),
        EventKind::Modify(ModifyKind::Name(RenameMode::To))
        | EventKind::Modify(ModifyKind::Name(RenameMode::Both))
        | EventKind::Modify(ModifyKind::Name(RenameMode::Any)) => Some("moved"),
        // Size growth after held-degrade partial ingest (#54).
        // Windows reports FILE_ACTION_MODIFIED as ModifyKind::Any (not Data).
        EventKind::Modify(ModifyKind::Data(_)) | EventKind::Modify(ModifyKind::Any) => {
            Some("modified")
        }
        // Rename from / Access / metadata-only are not ingest triggers here
        _ => None,
    }
}

/// Extract the videos and new folders we care about from a notify event.
pub fn extract_detected_paths(event: &Event) -> Vec<(PathBuf, &'static str)> {
    let Some(kind_label) = classify_event_kind(&event.kind) else {
        return Vec::new();
    };

    let paths: Vec<&PathBuf> = match &event.kind {
        // Both: notify typically puts [from, to]; prefer the destination
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if event.paths.len() >= 2 => {
            vec![event.paths.last().unwrap()]
        }
        _ => event.paths.iter().collect(),
    };

    paths
        .into_iter()
        .filter(|p| {
            // A folder moved in is one event for everything inside it
            if p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return kind_label != "modified";
            }
            // Not yet visible, or a regular file
            scanner::is_video_path(p) && (!p.exists() || p.is_file())
        })
        .map(|p| (p.clone(), kind_label))
        .collect()
}

#[derive(Clone, Default)]
struct SessionFlags {
    stop: Arc<AtomicBool>,
    /// Carried by the jobs this session queued
    cancel_jobs: Arc<AtomicBool>,
    /// The user sent the waiting videos on
    import_waiting: Arc<AtomicBool>,
    /// Why new videos are not taken in for now
    settings_problem: Arc<Mutex<Option<String>>>,
}

struct ActiveWatch {
    _watcher: RecommendedWatcher,
    watched_paths: Vec<String>,
    flags: SessionFlags,
    worker: Option<JoinHandle<()>>,
}

#[allow(non_upper_case_globals)]
const worker_join_timeout: Duration = Duration::from_secs(3);

/// Process-wide watcher controller managed as Tauri state.
pub struct WatcherManager {
    inner: Mutex<Option<ActiveWatch>>,
    problem: Mutex<Option<String>>,
}

impl Default for WatcherManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WatcherManager {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            problem: Mutex::new(None),
        }
    }

    pub fn status(&self) -> WatcherStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref();
        let paused = active.and_then(|a| lock_text(&a.flags.settings_problem).clone());
        WatcherStatus {
            running: active.is_some(),
            watched_paths: active.map(|a| a.watched_paths.clone()).unwrap_or_default(),
            problem: paused.or_else(|| lock_text(&self.problem).clone()),
            waiting: 0,
        }
    }

    /// [`status`] including the videos that wait, which only the library knows
    pub fn status_with_waiting(&self, db: &Mutex<Database>) -> Result<WatcherStatus> {
        let mut status = self.status();
        status.waiting = lock_db(db)?.waiting_videos(&status.watched_paths)?.len();
        Ok(status)
    }

    /// The user's answer about the videos that wait: take them in, without moving them,
    /// or leave them alone from now on
    pub fn answer_waiting(&self, db: &Mutex<Database>, import: bool) -> Result<()> {
        if !import {
            let folders = self.status().watched_paths;
            return Ok(lock_db(db)?.leave_waiting_videos(&folders)?);
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().context("監控沒有在執行，請先開始監控")?;
        active.flags.import_waiting.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn set_problem(&self, problem: Option<String>) {
        *self.problem.lock().unwrap_or_else(|e| e.into_inner()) = problem;
    }

    pub fn is_running(&self) -> bool {
        self.status().running
    }

    /// True when a running session already covers exactly these folders and misses none
    pub fn is_watching(&self, paths: &[PathBuf]) -> bool {
        let status = self.status();
        status.running
            && status.problem.is_none()
            && status.watched_paths.iter().map(Path::new).eq(paths)
    }

    /// Signal stop drop the notify watcher and detach the ingest worker.
    /// Also cancels the jobs it queued.
    /// Does not join — call [`join_worker`] off the UI thread.
    pub fn request_stop(&self) -> Result<Option<JoinHandle<()>>> {
        self.end_session(true)
    }

    /// Like [`request_stop`] before starting again: queued jobs still run
    pub fn request_restart(&self) -> Result<Option<JoinHandle<()>>> {
        self.end_session(false)
    }

    fn end_session(&self, cancel_jobs: bool) -> Result<Option<JoinHandle<()>>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|e| anyhow::anyhow!("Watcher lock poisoned: {}", e))?;
        self.set_problem(None);
        if let Some(mut active) = guard.take() {
            active.flags.stop.store(true, Ordering::SeqCst);
            active.flags.cancel_jobs.store(cancel_jobs, Ordering::SeqCst);
            // Dropping RecommendedWatcher ends the notify callback and closes tx
            drop(active._watcher);
            Ok(active.worker.take())
        } else {
            Ok(None)
        }
    }

    /// Join a detached ingest worker with a timeout (never blocks forever).
    pub fn join_worker(handle: JoinHandle<()>, timeout: Duration) {
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = handle.join();
            let _ = done_tx.send(());
        });
        match done_rx.recv_timeout(timeout) {
            Ok(()) => {}
            Err(_) => {
                eprintln!(
                    "watcher: ingest worker join timed out after {:?}; left detached",
                    timeout
                );
            }
        }
    }

    /// Request stop then join with timeout. Prefer async commands + spawn_blocking
    /// for UI paths; this is for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop_with_timeout(&self, timeout: Duration) -> Result<()> {
        if let Some(handle) = self.request_stop()? {
            Self::join_worker(handle, timeout);
        }
        Ok(())
    }

    /// Stop monitoring if active. Idempotent. Uses [`worker_join_timeout`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop(&self) -> Result<()> {
        self.stop_with_timeout(worker_join_timeout)
    }

    /// Start monitoring `paths`; `missing` folders are told in the status. Caller should
    /// have already stopped any prior session via [`request_stop`] + [`join_worker`] when
    /// on the UI path. If still running this will stop with timeout first.
    pub fn start(
        &self,
        paths: Vec<PathBuf>,
        missing: &[String],
        app: AppHandle,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
    ) -> Result<WatcherStatus> {
        self.spawn_watch(paths, missing, Some(app), db, queue, WatcherOptions::default())
    }

    /// Start with the program. Without readable settings nobody knows what to watch, so this
    /// waits until they are repaired or reset. Blocks meanwhile.
    pub fn start_when_settings_can_be_read(
        &self,
        load_settings: impl Fn() -> Result<AppSettings>,
        app: Option<AppHandle>,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
        options: WatcherOptions,
        tell: impl Fn(),
    ) {
        let mut told: Option<String> = None;
        let settings = loop {
            match load_settings() {
                Ok(settings) => break settings,
                Err(e) => {
                    let problem = format!("{e:#}");
                    if told.as_ref() != Some(&problem) {
                        self.set_problem(Some(problem.clone()));
                        told = Some(problem);
                        tell();
                    }
                    thread::sleep(options.settings_retry_delay);
                }
            }
        };
        if told.is_some() && *lock_text(&self.problem) == told {
            self.set_problem(None);
        }
        self.start_on_launch(&settings, app, db, queue, options);
        tell();
    }

    /// Start with the program, if the user asked for that. The program opens either way,
    /// so a reason not to start only ends up in the status.
    pub fn start_on_launch(
        &self,
        settings: &AppSettings,
        app: Option<AppHandle>,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
        options: WatcherOptions,
    ) {
        if !settings.watch_on_startup {
            return;
        }
        let (paths, missing) = resolve_watch_paths(&settings.scan_directories);
        // A network folder that does not answer takes long enough for the user to be first
        if self.is_running() {
            return;
        }
        if let Err(e) = self.spawn_watch(paths, &missing, app, db, queue, options) {
            self.set_problem(Some(format!("監控沒有啟動：{e:#}")));
        }
    }

    /// Headless notify→ingest→enqueue for integration tests (no AppHandle / workers).
    #[cfg(feature = "test-support")]
    pub fn start_for_test(
        &self,
        paths: Vec<PathBuf>,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
        options: WatcherOptions,
    ) -> Result<WatcherStatus> {
        self.spawn_watch(paths, &[], None, db, queue, options)
    }

    fn spawn_watch(
        &self,
        paths: Vec<PathBuf>,
        missing: &[String],
        app: Option<AppHandle>,
        db: Arc<Mutex<Database>>,
        queue: Arc<TaskQueue>,
        options: WatcherOptions,
    ) -> Result<WatcherStatus> {
        if paths.is_empty() {
            anyhow::bail!(missing_folders_message(missing));
        }

        if let Some(handle) = self.request_restart()? {
            Self::join_worker(handle, worker_join_timeout);
        }

        let (tx, rx): (Sender<DetectedPath>, Receiver<DetectedPath>) = mpsc::channel();
        let flags = SessionFlags::default();

        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                match res {
                    Ok(event) => {
                        for (path, kind) in extract_detected_paths(&event) {
                            let _ = tx.send(DetectedPath { path, kind });
                        }
                    }
                    Err(e) => eprintln!("watcher: notify error: {:#}", e),
                }
            },
            Config::default(),
        )
        .context("Failed to create filesystem watcher")?;

        let mut watched_paths = Vec::new();
        for path in &paths {
            watcher
                .watch(path, RecursiveMode::Recursive)
                .with_context(|| format!("Failed to watch {}", path.display()))?;
            watched_paths.push(path.to_string_lossy().to_string());
        }

        let worker_flags = flags.clone();
        let suppressions = Arc::new(PathSuppression::default());
        // Without an app (tests) nothing runs the queue by itself
        if let Some(app) = app.clone() {
            queue
                .bind_and_start(app, Arc::clone(&db), Arc::clone(&suppressions))
                .map_err(|e| anyhow::anyhow!("Failed to bind task queue: {}", e))?;
        } else {
            queue
                .bind_database(Arc::clone(&db))
                .map_err(|e| anyhow::anyhow!("Failed to bind task queue: {}", e))?;
        }

        persist_stability_warns(&db, &options.stability);

        let worker_suppressions = Arc::clone(&suppressions);
        let worker_queue = Arc::clone(&queue);
        let folders = watched_paths.clone();
        let worker = thread::Builder::new()
            .name("dam-watcher-ingest".into())
            .spawn(move || {
                ingest_worker(
                    rx,
                    worker_flags,
                    folders,
                    app,
                    db,
                    worker_suppressions,
                    worker_queue,
                    options,
                )
            })
            .context("Failed to spawn watcher ingest worker")?;

        let mut guard = self
            .inner
            .lock()
            .map_err(|e| anyhow::anyhow!("Watcher lock poisoned: {}", e))?;
        let replaced = guard.replace(ActiveWatch {
            _watcher: watcher,
            watched_paths,
            flags,
            worker: Some(worker),
        });
        drop(guard);
        // The user and the program opening can start at the same moment
        if let Some(other) = replaced {
            other.flags.stop.store(true, Ordering::SeqCst);
        }
        self.set_problem(
            (!missing.is_empty())
                .then(|| format!("{}，只監控其他資料夾", missing_folders_message(missing))),
        );
        Ok(self.status())
    }
}

impl Drop for WatcherManager {
    fn drop(&mut self) {
        if let Ok(Some(handle)) = self.request_stop() {
            Self::join_worker(handle, Duration::from_secs(2));
        }
    }
}

fn lock_text(text: &Mutex<Option<String>>) -> MutexGuard<'_, Option<String>> {
    text.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_db(db: &Mutex<Database>) -> Result<MutexGuard<'_, Database>> {
    db.lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {e}"))
}

/// What the watcher remembers of its folders, to tell new videos from old ones when it
/// starts again. File dates cannot: a moved or unpacked video keeps its old one.
impl Database {
    /// `folder`: looked through before, with the number of its disk as `size` and the
    /// exclude rules of that time. `waiting`: an old video the user has not decided about.
    /// `gone`: an old video that was not there the last time, or left the library. `left`:
    /// stays where it is without being in the library, as a duplicate or because the user
    /// said so. A video in the library needs no row
    pub(crate) fn install_watch_seen_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS WatchSeen (
                path TEXT PRIMARY KEY,
                size INTEGER,
                state TEXT NOT NULL CHECK (state IN ('folder', 'waiting', 'gone', 'left')),
                exclude_rules TEXT
            );
            CREATE TRIGGER IF NOT EXISTS watch_seen_ai_files AFTER INSERT ON Files BEGIN
                DELETE FROM WatchSeen WHERE path = NEW.path;
            END;
            CREATE TRIGGER IF NOT EXISTS watch_seen_ad_files AFTER DELETE ON Files BEGIN
                INSERT OR IGNORE INTO WatchSeen (path, size, state)
                VALUES (OLD.path, OLD.size, 'gone');
            END;",
        )
    }

    pub(crate) fn remember_watched(&self, path: &str, size: u64, state: &str) -> SqliteResult<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO WatchSeen (path, size, state) VALUES (?1, ?2, ?3)",
            params![normalize_db_path(path), size as i64, state],
        )?;
        Ok(())
    }

    fn set_watched_state(&self, video: &Path, state: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE WatchSeen SET state = ?2 WHERE path = ?1",
            params![video.to_string_lossy(), state],
        )?;
        Ok(())
    }

    /// Videos in `folders` the user has not decided about
    fn waiting_videos(&self, folders: &[String]) -> SqliteResult<Vec<PathBuf>> {
        let folders: Vec<String> = folders.iter().map(|f| normalize_db_path(f)).collect();
        let mut stmt = self.conn.prepare(
            "SELECT path FROM WatchSeen WHERE state = 'waiting'
             AND path NOT IN (SELECT path FROM Files)
             AND path NOT IN (SELECT path FROM DuplicateTombstones)
             ORDER BY path",
        )?;
        let mut videos = stmt
            .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<SqliteResult<Vec<_>>>()?;
        videos.retain(|video| folders.iter().any(|folder| video.starts_with(folder)));
        Ok(videos)
    }

    fn leave_waiting_videos(&self, folders: &[String]) -> SqliteResult<()> {
        let tx = self.immediate_tx()?;
        for video in self.waiting_videos(folders)? {
            self.set_watched_state(&video, "left")?;
        }
        tx.commit()
    }

    fn is_left(&self, path: &str, size: u64) -> bool {
        let found = self.conn.query_row(
            "SELECT 1 FROM WatchSeen WHERE path = ?1 AND size = ?2 AND state = 'left'",
            params![normalize_db_path(path), size as i64],
            |_| Ok(()),
        );
        found.is_ok()
    }

    /// Compares what is in `folder` with the last look and returns the new videos. Those
    /// that look could not see are old and wait for the user: the ones an exclude rule hid,
    /// and all of them when it is the first look at this folder or at this disk.
    fn new_since_last_look(
        &self,
        folder: &str,
        disk: u64,
        rules: &[String],
        walk: ScanWalk,
    ) -> SqliteResult<Vec<ScannedFile>> {
        let root = Path::new(folder);
        let folder = normalize_db_path(folder);
        let tx = self.immediate_tx()?;
        let rules_then: Option<String> = tx
            .query_row(
                "SELECT exclude_rules FROM WatchSeen
                 WHERE path = ?1 AND size = ?2 AND state = 'folder'",
                params![folder, disk as i64],
                |row| row.get(0),
            )
            .optional()?;
        let rules_then = rules_then.map(|rules| {
            compile_scan_exclude_patterns(&rules.lines().map(String::from).collect::<Vec<_>>())
        });
        let in_library = tx
            .prepare("SELECT path FROM Files")?
            .query_map([], |row| row.get(0))?
            .collect::<SqliteResult<HashSet<String>>>()?;
        let mut seen = tx
            .prepare(
                "SELECT path, size, 'left' FROM DuplicateTombstones
                 UNION ALL SELECT path, size, state FROM WatchSeen",
            )?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<SqliteResult<HashMap<String, (Option<i64>, String)>>>()?;

        let mut new = Vec::new();
        for file in walk.files {
            let Some(path) = file.path.to_str().map(normalize_db_path) else {
                continue;
            };
            let known = seen.remove(&path);
            if in_library.contains(&path) {
                continue;
            }
            let same = |size: Option<i64>| size.is_none_or(|size| size == file.size as i64);
            let old = match known.as_ref().map(|(size, state)| (*size, state.as_str())) {
                Some((_, "waiting")) => true,
                // Another size is another video under a name that was used before
                Some((size, "left")) if same(size) => continue,
                Some((size, "gone")) if same(size) => true,
                // An empty file is a download that has only just begun
                _ if file.size == 0 => false,
                _ => rules_then.as_ref().is_none_or(|rules| {
                    path_matches_compiled_scan_exclude(&file.path, Some(root), rules)
                }),
            };
            if old {
                self.remember_watched(&path, file.size, "waiting")?;
            } else {
                new.push(file);
            }
        }
        for (path, (_, state)) in seen {
            if state == "waiting" && Path::new(&path).starts_with(&folder) {
                self.set_watched_state(Path::new(&path), "gone")?;
            }
        }
        if !walk.cut_short {
            tx.execute(
                "INSERT OR REPLACE INTO WatchSeen (path, size, state, exclude_rules)
                 VALUES (?1, ?2, 'folder', ?3)",
                params![folder, disk as i64, rules.join("\n")],
            )?;
        }
        tx.commit()?;
        Ok(new)
    }
}

/// Videos that arrived in `folders` while nothing was watching
fn missed_videos(
    folders: &[String],
    db: &Mutex<Database>,
    options: &ScanWalkOptions,
    stop: &AtomicBool,
) -> Result<Vec<ScannedFile>> {
    let mut walks = Vec::new();
    for folder in folders {
        // Takes a while for a large folder, so without the lock
        let disk = disk_number(Path::new(folder));
        let walk = scanner::scan_directories_with_options(std::slice::from_ref(folder), options);
        for problem in walk.unreadable.iter().take(20) {
            app_log::warn(&format!("watcher: could not read {problem}"));
        }
        if stop.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        walks.push((folder, disk, walk));
    }
    let guard = lock_db(db)?;
    let mut missed = Vec::new();
    for (folder, disk, walk) in walks {
        missed.extend(guard.new_since_last_look(folder, disk, &options.exclude_patterns, walk)?);
    }
    if missed.iter().filter(|file| file.size > 0).count() > max_unasked_videos {
        let tx = guard.immediate_tx()?;
        for file in missed.iter().filter(|file| file.size > 0) {
            guard.remember_watched(&file.path.to_string_lossy(), file.size, "waiting")?;
        }
        tx.commit()?;
        missed.retain(|file| file.size == 0);
    }
    Ok(missed)
}

#[allow(clippy::too_many_arguments)]
fn ingest_worker(
    rx: Receiver<DetectedPath>,
    flags: SessionFlags,
    folders: Vec<String>,
    app: Option<AppHandle>,
    db: Arc<Mutex<Database>>,
    suppressions: Arc<PathSuppression>,
    queue: Arc<TaskQueue>,
    options: WatcherOptions,
) {
    let SessionFlags {
        stop: stop_flag,
        cancel_jobs,
        import_waiting,
        settings_problem,
    } = flags;
    let mut recent: VecDeque<(String, Instant)> = VecDeque::new();
    // Videos of a folder that arrived as a whole. Files copied in one by one also
    // send their own event, which goes first
    let mut in_folder: VecDeque<DetectedPath> = VecDeque::new();
    // Still being written when the wait ended; their next change starts another wait
    let mut unfinished: HashSet<String> = HashSet::new();

    // None without an app, unless a test has its own
    let load_settings = || match (&app, &options.settings_dir) {
        (Some(app), _) => pipeline::load_settings(app).map(Some),
        (None, Some(dir)) => crate::settings::SettingsStore::new(dir).load().map(Some),
        (None, None) => Ok(None),
    };
    // Shown in the status until the settings can be read again
    let pause = |error: &anyhow::Error| {
        let error = format!("{error:#}");
        crate::commands::persist_settings_warning(&db, &error);
        let problem = format!("{error}。新影片暫不匯入，修好後會自動補收");
        if lock_text(&settings_problem).replace(problem.clone()).as_ref() != Some(&problem) {
            if let Some(app) = &app {
                let _ = app.emit(status_event_name, ());
            }
        }
    };

    // The folders are being watched by now, so nothing slips in between. Looked through
    // again after a time without settings, when new videos were left where they are
    let mut next_look = Some(Instant::now());
    // The user has already said yes to these, but not to what came since
    let mut waiting_again: Vec<PathBuf> = Vec::new();

    while !stop_flag.load(Ordering::SeqCst) {
        if next_look.is_some_and(|at| at <= Instant::now()) {
            next_look = None;
            match load_settings() {
                Ok(settings) => {
                    let walk_options = ScanWalkOptions {
                        exclude_patterns: settings.unwrap_or_default().scan_exclude_patterns,
                    };
                    match missed_videos(&folders, &db, &walk_options, &stop_flag) {
                        Ok(missed) => {
                            for ScannedFile { path, size, .. } in missed {
                                if size == 0 {
                                    unfinished.insert(path.to_string_lossy().to_string());
                                } else {
                                    in_folder.push_back(DetectedPath { path, kind: "missed" });
                                }
                            }
                        }
                        Err(e) => app_log::warn(&format!(
                            "watcher: looking for missed videos failed: {e:#}"
                        )),
                    }
                    lock_text(&settings_problem).take();
                    for path in waiting_again.drain(..) {
                        in_folder.push_back(DetectedPath { path, kind: waiting_kind });
                    }
                    if let Some(app) = app.as_ref().filter(|_| !stop_flag.load(Ordering::SeqCst)) {
                        tell_waiting(app, &db, &folders);
                    }
                }
                Err(e) => {
                    pause(&e);
                    next_look = Some(Instant::now() + options.settings_retry_delay);
                }
            }
        }

        // Asked again while they are still being taken: once is enough
        if import_waiting.swap(false, Ordering::SeqCst)
            && !in_folder.iter().any(|d| d.kind == waiting_kind)
        {
            match lock_db(&db).and_then(|guard| Ok(guard.waiting_videos(&folders)?)) {
                Ok(videos) => {
                    for path in videos {
                        if path.is_file() {
                            in_folder.push_back(DetectedPath { path, kind: waiting_kind });
                        } else if let Ok(guard) = db.lock() {
                            let _ = guard.set_watched_state(&path, "gone");
                        }
                    }
                }
                Err(e) => app_log::warn(&format!("watcher: waiting videos lookup failed: {e:#}")),
            }
        }

        let wait = Duration::from_millis(if in_folder.is_empty() { 200 } else { 0 });
        let detected = match rx.recv_timeout(wait) {
            Ok(d) => d,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let Some(d) = in_folder.pop_front() else { continue };
                let key = d.path.to_string_lossy();
                let size = d.path.metadata().map_or(0, |m| m.len());
                // Taken by its own event, or called off by the user, since it was listed
                let settled = |guard: &Database| {
                    guard.is_left(&key, size)
                        || matches!(guard.get_file_by_path(&key), Ok(Some(_)))
                };
                if db.lock().is_ok_and(|guard| settled(&guard)) {
                    continue;
                }
                d
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        let path_key = detected.path.to_string_lossy().to_string();
        // A change is judged by size below: the last one may follow right after another
        if detected.kind != "modified"
            && is_duplicate(&mut recent, &path_key, options.debounce_window)
        {
            continue;
        }

        if detected.path.is_dir() {
            let walk = scanner::scan_directories_with_options(&[path_key], &Default::default());
            let new = db.lock().map_err(|e| anyhow::anyhow!("{e}")).and_then(|guard| {
                scanner::filter_scanned_for_rescan_mode(&guard, &walk.files, false)
            });
            match new {
                Ok(files) => in_folder.extend(files.into_iter().map(|f| DetectedPath {
                    path: f.path,
                    kind: detected.kind,
                })),
                Err(e) => eprintln!("watcher: folder lookup failed: {e:#}"),
            }
            continue;
        }

        // Ignore destinations we just moved/created (recursive watch re-entry)
        if suppressions.is_suppressed(&detected.path) {
            eprintln!(
                "watcher: skip self-generated path {}",
                detected.path.display()
            );
            continue;
        }

        // Modify(Data): only refresh rows that grew after a prior ingest
        // (held-degrade partial). Skip unknown paths (Create owns first ingest)
        // unless their first wait ended before the write did,
        // and skip when disk size has not grown past the DB size (#54).
        if detected.kind == "modified" {
            let disk_size = match fs::metadata(&detected.path) {
                Ok(meta) if meta.is_file() => meta.len(),
                _ => continue,
            };
            let existing_size = match db.lock() {
                Ok(guard) => match guard.get_file_by_path(&path_key) {
                    Ok(Some(row)) => row.size,
                    Ok(None) if unfinished.contains(&path_key) => 0,
                    Ok(None) => continue,
                    Err(_) => continue,
                },
                Err(_) => continue,
            };
            if existing_size >= disk_size {
                continue;
            }
        }

        let waited_before = unfinished.remove(&path_key);

        // I/O outside DB lock: wait for write stability then confirm size
        let stop_for_wait = Arc::clone(&stop_flag);
        let stability = options.stability.clone();
        let (scanned, held_degraded) = match prepare_scanned_file(
            &detected.path,
            &stability,
            move || stop_for_wait.load(Ordering::SeqCst),
        ) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => continue,
            Err(e) => {
                eprintln!(
                    "watcher: skip ingest for {}: {:#}",
                    detected.path.display(),
                    e
                );
                if matches!(e.downcast_ref(), Some(StabilityError::TimedOut { .. })) {
                    unfinished.insert(path_key.clone());
                    if waited_before {
                        continue;
                    }
                }
                let _ = emit_event(
                    app.as_ref(),
                    WatcherFileEvent {
                        path: path_key,
                        kind: detected.kind.to_string(),
                        file_id: None,
                        error: Some(e.to_string()),
                    },
                );
                continue;
            }
        };

        if held_degraded {
            let message = format!(
                "stability: held degrade accepted partial/stable size for {}",
                scanned.path.display()
            );
            persist_stability_error_log(&db, Some(&scanned.path), &message);
        }

        // Re-check after stability wait (move may have suppressed meanwhile)
        if suppressions.is_suppressed(&scanned.path) {
            eprintln!(
                "watcher: skip self-generated path after stability {}",
                scanned.path.display()
            );
            continue;
        }

        let path_str = match scanned.path.to_str() {
            Some(s) => s.to_string(),
            None => continue,
        };

        let settings = match load_settings() {
            Ok(settings) => settings,
            Err(e) => {
                // Without the exclude rules and folders of the user the file stays as it is
                pause(&e);
                next_look.get_or_insert(Instant::now() + options.settings_retry_delay);
                if detected.kind == waiting_kind {
                    // A look leaves these to the user, who has already answered
                    waiting_again.push(detected.path.clone());
                }
                let _ = emit_event(
                    app.as_ref(),
                    WatcherFileEvent {
                        path: path_str,
                        kind: detected.kind.to_string(),
                        file_id: None,
                        error: Some(format!("{e:#}")),
                    },
                );
                continue;
            }
        };

        // Scan exclude patterns also apply to watcher ingest (#96)
        if let Some(ref settings) = settings {
            let root = settings
                .scan_directories
                .iter()
                .map(std::path::PathBuf::from)
                .find(|r| scanned.path.starts_with(r));
            let excluded = match root.as_ref() {
                Some(r) => crate::settings::path_matches_scan_exclude_under_root(
                    &scanned.path,
                    r,
                    &settings.scan_exclude_patterns,
                ),
                None => crate::settings::path_matches_scan_exclude(
                    &scanned.path,
                    &settings.scan_exclude_patterns,
                ),
            };
            if excluded {
                eprintln!("watcher: skip excluded path {}", scanned.path.display());
                continue;
            }
        }

        // Short lock: register only
        let (imported, jobs) = {
            let db_guard = match db.lock() {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("watcher: db lock error: {}", e);
                    continue;
                }
            };
            let compute_phash = settings
                .as_ref()
                .map(|s| s.scan_compute_phash)
                .unwrap_or(true);
            match scanner::import_files_pending_phash(
                &db_guard,
                &[scanned],
                Some(&suppressions),
                compute_phash,
            ) {
                Ok((entries, jobs)) => (entries.into_iter().next(), jobs),
                Err(e) => {
                    eprintln!("watcher: import failed for {}: {:#}", path_str, e);
                    let _ = emit_event(
                        app.as_ref(),
                        WatcherFileEvent {
                            path: path_str.clone(),
                            kind: detected.kind.to_string(),
                            file_id: None,
                            error: Some(e.to_string()),
                        },
                    );
                    continue;
                }
            }
        };

        // Exact phash dedup may have removed the provisional row during import
        let Some(entry) = imported else {
            eprintln!(
                "watcher: skip ingest for {} (exact phash duplicate of existing row)",
                path_str
            );
            let _ = emit_event(
                app.as_ref(),
                WatcherFileEvent {
                    path: path_str,
                    kind: detected.kind.to_string(),
                    file_id: None,
                    error: Some("skipped: exact phash duplicate".to_string()),
                },
            );
            continue;
        };

        // Suspected near-phash / path collision: keep row but do not auto-enqueue pipeline
        let blocks_pipeline = {
            match db.lock() {
                Ok(g) => g
                    .get_file_by_id(entry.file_id)
                    .map(|f| crate::file_status::blocks_auto_pipeline(&f.status))
                    .unwrap_or(false),
                Err(_) => false,
            }
        };

        let file_id = entry.file_id;
        let is_new = entry.is_new;

        // ffprobe media info outside DB lock; failures leave fields empty (#130)
        if let Err(e) = scanner::fill_media_info_for_imported(&db, std::slice::from_ref(&entry)) {
            eprintln!(
                "watcher: media info fill failed for file {}: {:#}",
                file_id, e
            );
        }

        let _ = emit_event(
            app.as_ref(),
            WatcherFileEvent {
                path: path_str,
                kind: detected.kind.to_string(),
                file_id: Some(file_id),
                error: None,
            },
        );

        // Path already known and no phash work: do not re-enqueue pipeline
        // (documented: known path with no phash job -> don't enqueue)
        if !is_new && jobs.is_empty() {
            eprintln!(
                "watcher: path dedup skip queue for existing file_id {}",
                file_id
            );
            continue;
        }

        // Submit phash then pipeline to the shared queue (same-file serial FIFO)
        if cancel_jobs.load(Ordering::SeqCst) {
            break;
        }

        for job in jobs {
            match queue.enqueue_phash(job, Some(Arc::clone(&cancel_jobs))) {
                Ok(job_id) => {
                    eprintln!("watcher: enqueued phash job {} for file {}", job_id, file_id);
                }
                Err(e) => {
                    eprintln!("watcher: failed to enqueue phash for file {}: {}", file_id, e);
                }
            }
        }

        if blocks_pipeline {
            eprintln!(
                "watcher: skip pipeline enqueue for blocked status file_id {}",
                file_id
            );
            continue;
        }

        let mut base_options = options
            .pipeline_override
            .clone()
            .unwrap_or_else(PipelineOptions::from_env);
        // Moving a batch of old videos is left to the organize preview
        base_options.enable_move &= detected.kind != waiting_kind;
        if base_options.is_noop() {
            continue;
        }

        // Soften options when this path is an already-organized library row
        // (e.g. move landed under watch and suppress window missed)
        let Some(settings) = settings else {
            // Headless tests: enqueue pipeline with override as-is (no settings soften)
            match queue.enqueue_pipeline(file_id, base_options, Some(Arc::clone(&cancel_jobs))) {
                Ok(job_id) => {
                    eprintln!(
                        "watcher: enqueued pipeline job {} for file {} (headless)",
                        job_id, file_id
                    );
                }
                Err(e) => {
                    eprintln!(
                        "watcher: failed to enqueue pipeline for file {}: {}",
                        file_id, e
                    );
                }
            }
            continue;
        };
        let pipeline_opts = {
            let db_guard = match db.lock() {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("watcher: db lock error before pipeline enqueue: {}", e);
                    continue;
                }
            };
            match pipeline::options_for_existing_file(
                &db_guard,
                file_id,
                &base_options,
                Some(&settings),
            ) {
                Ok(opts) => opts,
                Err(e) => {
                    eprintln!(
                        "watcher: options_for_existing_file failed for {}: {:#}",
                        file_id, e
                    );
                    base_options
                }
            }
        };

        if pipeline_opts.is_noop() {
            eprintln!(
                "watcher: skip pipeline enqueue for already-organized file {}",
                file_id
            );
            continue;
        }

        match queue.has_active_pipeline(file_id) {
            Ok(true) => {
                eprintln!(
                    "watcher: skip pipeline enqueue file {} already queued/running",
                    file_id
                );
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                eprintln!("watcher: has_active_pipeline check failed: {}", e);
            }
        }

        match queue.enqueue_pipeline(file_id, pipeline_opts, Some(Arc::clone(&cancel_jobs))) {
            Ok(job_id) => {
                eprintln!(
                    "watcher: enqueued pipeline job {} for file {}",
                    job_id, file_id
                );
            }
            Err(e) => {
                eprintln!(
                    "watcher: failed to enqueue pipeline for file {}: {}",
                    file_id, e
                );
            }
        }
    }
}

fn prepare_scanned_file<F>(
    path: &Path,
    stability: &StabilityOptions,
    should_abort: F,
) -> Result<Option<(ScannedFile, bool)>>
where
    F: FnMut() -> bool,
{
    if !scanner::is_video_path(path) {
        return Ok(None);
    }

    let StableOutcome {
        size,
        held_degraded,
    } = match file_stability::wait_until_stable(path, stability, should_abort) {
        Ok(outcome) => outcome,
        Err(StabilityError::Aborted { .. }) => return Ok(None),
        Err(StabilityError::Missing { .. }) => return Ok(None),
        Err(e) => {
            // TimedOut / Io: surface to caller for UI error emit; do not touch status
            return Err(e.into());
        }
    };

    if size == 0 {
        return Ok(None);
    }

    let mtime = crate::ffmpeg::file_mtime_unix(path);

    Ok(Some((
        ScannedFile {
            path: path.to_path_buf(),
            size,
            mtime,
        },
        held_degraded,
    )))
}

/// Persist stability config / held-degrade warns to app_log + ErrorLog (#54)
fn persist_stability_warns(db: &Arc<Mutex<Database>>, stability: &StabilityOptions) {
    let mut messages: Vec<String> = StabilityOptions::env_startup_warnings().to_vec();
    for message in stability.ineffective_held_degrade_warnings() {
        if !messages.iter().any(|existing| existing == &message) {
            app_log::warn(&message);
            messages.push(message);
        }
    }
    for message in messages {
        persist_stability_error_log(db, None, &message);
    }
}

fn persist_stability_error_log(db: &Arc<Mutex<Database>>, path: Option<&Path>, message: &str) {
    let path_str = path.map(|p| p.to_string_lossy().to_string());
    let Ok(guard) = db.lock() else {
        return;
    };
    match guard.has_error_log_entry(
        stability_error_category,
        path_str.as_deref(),
        message,
    ) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!("watcher: ErrorLog dedupe check failed: {e}");
            return;
        }
    }
    if let Err(e) = guard.insert_error_log_with_level(
        stability_error_category,
        None,
        path_str.as_deref(),
        message,
        None,
        "warn",
    ) {
        eprintln!("watcher: failed to write ErrorLog: {e}");
    }
}

fn is_duplicate(
    recent: &mut VecDeque<(String, Instant)>,
    path_key: &str,
    debounce_window: Duration,
) -> bool {
    let now = Instant::now();
    while let Some((_, at)) = recent.front() {
        if now.duration_since(*at) > debounce_window {
            recent.pop_front();
        } else {
            break;
        }
    }
    if recent.iter().any(|(p, _)| p == path_key) {
        return true;
    }
    recent.push_back((path_key.to_string(), now));
    while recent.len() > debounce_capacity {
        recent.pop_front();
    }
    false
}

/// Say on whatever page is open that old videos wait for an answer
fn tell_waiting(app: &AppHandle, db: &Mutex<Database>, folders: &[String]) {
    match lock_db(db).and_then(|guard| Ok(guard.waiting_videos(folders)?.len())) {
        Ok(0) => {}
        Ok(waiting) => crate::browser_links::notify(
            app,
            true,
            format!("監控資料夾裡有 {waiting} 部影片尚未入庫，請到「設定 → 目錄監控」決定要不要處理"),
        ),
        Err(e) => app_log::warn(&format!("watcher: waiting videos lookup failed: {e:#}")),
    }
    let _ = app.emit(status_event_name, ());
}

fn emit_event(app: Option<&AppHandle>, payload: WatcherFileEvent) -> Result<()> {
    let Some(app) = app else {
        return Ok(());
    };
    app.emit(watcher_event_name, payload)
        .context("Failed to emit watcher-file-detected")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::CreateKind;
    use std::fs;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = crate::test_dir().join(format!(
            "idam_watcher_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_watch_paths_filters_empty_missing_and_dupes() {
        let dir_a = unique_temp_dir("a");
        let dir_b = unique_temp_dir("b");
        let missing = dir_a.join("nope-missing");

        let raw = vec![
            String::new(),
            "   ".to_string(),
            dir_a.to_string_lossy().to_string(),
            dir_a.to_string_lossy().to_string(),
            missing.to_string_lossy().to_string(),
            dir_b.to_string_lossy().to_string(),
            "/tmp/this-path-should-not-exist-idam-watcher-xyz".to_string(),
        ];

        let (resolved, missing_paths) = resolve_watch_paths(&raw);
        assert_eq!(missing_paths.len(), 2);
        assert!(missing_folders_message(&missing_paths).contains("nope-missing"));
        assert_eq!(resolved.len(), 2);
        assert!(resolved.iter().any(|p| p == &dir_a));
        assert!(resolved.iter().any(|p| p == &dir_b));

        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn classify_handles_create_and_moved() {
        assert_eq!(
            classify_event_kind(&EventKind::Create(CreateKind::File)),
            Some("created")
        );
        assert_eq!(
            classify_event_kind(&EventKind::Modify(ModifyKind::Name(RenameMode::To))),
            Some("moved")
        );
        assert_eq!(
            classify_event_kind(&EventKind::Modify(ModifyKind::Name(RenameMode::Both))),
            Some("moved")
        );
        assert_eq!(
            classify_event_kind(&EventKind::Remove(notify::event::RemoveKind::File)),
            None
        );
        assert_eq!(
            classify_event_kind(&EventKind::Modify(ModifyKind::Data(
                notify::event::DataChange::Any
            ))),
            Some("modified")
        );
        assert_eq!(
            classify_event_kind(&EventKind::Modify(ModifyKind::Any)),
            Some("modified"),
            "Windows FILE_ACTION_MODIFIED arrives as ModifyKind::Any"
        );
    }

    #[test]
    fn extract_detected_paths_filters_non_video() {
        let dir = unique_temp_dir("extract");
        let video = dir.join("clip.mp4");
        let text = dir.join("notes.txt");
        fs::write(&video, b"fake").unwrap();
        fs::write(&text, b"x").unwrap();

        let event = Event {
            kind: EventKind::Create(CreateKind::File),
            paths: vec![video.clone(), text.clone()],
            attrs: Default::default(),
        };
        let found = extract_detected_paths(&event);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, video);
        assert_eq!(found[0].1, "created");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_rename_both_uses_destination() {
        let dir = unique_temp_dir("rename");
        let from = dir.join("old.mp4");
        let to = dir.join("new.mp4");
        fs::write(&to, b"fake").unwrap();

        let event = Event {
            kind: EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            paths: vec![from, to.clone()],
            attrs: Default::default(),
        };
        let found = extract_detected_paths(&event);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, to);
        assert_eq!(found[0].1, "moved");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_manager_stop_when_idle_is_ok() {
        let mgr = WatcherManager::new();
        assert!(!mgr.is_running());
        mgr.stop().expect("stop idle");
        assert!(!mgr.status().running);
        assert!(mgr.status().watched_paths.is_empty());
    }

    #[test]
    fn request_stop_then_join_with_timeout_is_fast_when_idle() {
        let mgr = WatcherManager::new();
        let handle = mgr.request_stop().expect("request");
        assert!(handle.is_none());
        let started = Instant::now();
        mgr.stop_with_timeout(Duration::from_millis(500))
            .expect("stop");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Runs the ingest worker on `events` until `done`, without the notify backend
    fn ingest(
        dir: &Path,
        stability: StabilityOptions,
        events: Receiver<DetectedPath>,
        done: impl Fn(&Database) -> bool,
    ) -> Vec<String> {
        let db = Database::new(dir.join("library.db").to_str().unwrap()).unwrap();
        let db = Arc::new(Mutex::new(db));
        let queue = Arc::new(TaskQueue::with_concurrency(1));
        queue.bind_database(Arc::clone(&db)).unwrap();
        let flags = SessionFlags::default();
        let options = WatcherOptions {
            stability,
            debounce_window: Duration::from_millis(20),
            settings_dir: None,
            settings_retry_delay: Duration::from_millis(20),
            pipeline_override: Some(PipelineOptions {
                enable_scrape: false,
                enable_move: false,
                enable_preview: false,
            }),
        };
        let worker = {
            let (flags, db) = (flags.clone(), Arc::clone(&db));
            thread::spawn(move || {
                let suppressions = Arc::new(PathSuppression::default());
                ingest_worker(events, flags, vec![], None, db, suppressions, queue, options)
            })
        };
        let started = Instant::now();
        while !done(&db.lock().unwrap()) && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(20));
        }
        flags.stop.store(true, Ordering::SeqCst);
        worker.join().unwrap();
        let files = db.lock().unwrap().get_files_with_metadata().unwrap();
        let mut names: Vec<String> = files
            .iter()
            .map(|f| Path::new(&f.file.path).file_name().unwrap().to_str().unwrap().to_string())
            .collect();
        names.sort();
        names
    }

    /// A download that takes longer than the wait used to be forgotten
    #[test]
    fn a_file_still_growing_at_the_timeout_is_taken_when_it_is_done() {
        let dir = unique_temp_dir("slow");
        let path = dir.join("slow.mp4");
        fs::write(&path, b"start").unwrap();
        let (tx, rx) = mpsc::channel();
        let send = |path: &Path, kind| {
            tx.send(DetectedPath { path: path.to_path_buf(), kind }).unwrap()
        };
        // A change to a file nobody announced stays ignored
        let unknown = dir.join("unknown.mp4");
        fs::write(&unknown, b"old").unwrap();
        send(&unknown, "modified");
        send(&path, "created");
        let writer = {
            let (tx, path) = (tx.clone(), path.clone());
            thread::spawn(move || {
                for size in 1..40 {
                    fs::write(&path, vec![7u8; size * 100]).unwrap();
                    let _ = tx.send(DetectedPath { path: path.clone(), kind: "modified" });
                    thread::sleep(Duration::from_millis(20));
                }
            })
        };
        let stability = StabilityOptions {
            timeout: Duration::from_millis(300),
            ..StabilityOptions::for_tests()
        };
        let names = ingest(&dir, stability, rx, |db| db.count_files().unwrap() > 0);
        writer.join().unwrap();
        assert_eq!(names, ["slow.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    fn waiting_in(db: &Mutex<Database>, dir: &Path) -> usize {
        let folders = [dir.to_string_lossy().to_string()];
        db.lock().unwrap().waiting_videos(&folders).unwrap().len()
    }

    /// The watcher starts: how many videos in `dir` are new, and how many wait
    fn look(db: &Mutex<Database>, dir: &Path, excluded: &[&str]) -> (usize, usize) {
        let folders = [dir.to_string_lossy().to_string()];
        let options = ScanWalkOptions {
            exclude_patterns: excluded.iter().map(|rule| rule.to_string()).collect(),
        };
        let new = missed_videos(&folders, db, &options, &AtomicBool::new(false)).unwrap();
        (new.len(), waiting_in(db, dir))
    }

    /// Taking old videos for new ones would move them without asking
    #[test]
    fn an_old_video_is_not_new_because_it_was_out_of_sight() {
        let temp = unique_temp_dir("look");
        let dir = temp.join("drive");
        let (old, away) = (dir.join("old.mp4"), temp.join("away.mp4"));
        let db = Mutex::new(Database::new(":memory:").unwrap());

        assert_eq!(look(&db, &dir, &[]), (0, 0), "the drive went away");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&old, b"old").unwrap();
        assert_eq!(look(&db, &dir, &[]), (0, 1), "still the first look");
        fs::rename(&old, &away).unwrap();
        assert_eq!(look(&db, &dir, &[]), (0, 0));
        fs::rename(&away, &old).unwrap();
        fs::write(dir.join("new.mp4"), b"new").unwrap();
        assert_eq!(look(&db, &dir, &[]), (1, 1));

        // The user scanned the folder and found it to be a duplicate
        let path = old.to_string_lossy();
        db.lock().unwrap().insert_duplicate_tombstone(&path, 3, None, None).unwrap();
        assert_eq!(look(&db, &dir, &[]), (1, 0));
        let _ = fs::remove_dir_all(&temp);
    }

    /// Taking them in and organizing them is what the settings page suggests
    #[test]
    fn an_organized_video_does_not_wait_again() {
        let dir = unique_temp_dir("organized");
        let old = dir.join("old.mp4");
        fs::write(&old, b"old").unwrap();
        let db = Mutex::new(Database::new(":memory:").unwrap());
        assert_eq!(look(&db, &dir, &[]), (0, 1));

        let guard = db.lock().unwrap();
        let (id, _) = guard.upsert_file(&old.to_string_lossy(), 3, None).unwrap();
        guard.update_file_path(id, "/library/old.mp4").unwrap();
        drop(guard);
        assert_eq!(waiting_in(&db, &dir), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_video_that_was_in_the_library_is_not_new() {
        let dir = unique_temp_dir("removed");
        let video = dir.join("video.mp4");
        let db = Mutex::new(Database::new(":memory:").unwrap());
        assert_eq!(look(&db, &dir, &[]), (0, 0));
        let in_library_and_removed = || {
            let guard = db.lock().unwrap();
            let (id, _) = guard.upsert_file(&video.to_string_lossy(), 5, None).unwrap();
            guard.delete_file_record(id).unwrap();
        };

        in_library_and_removed();
        fs::write(&video, b"video").unwrap();
        assert_eq!(look(&db, &dir, &[]), (0, 1));

        in_library_and_removed();
        fs::write(&video, b"another video under the same name").unwrap();
        assert_eq!(look(&db, &dir, &[]), (1, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_video_that_an_exclude_rule_hid_is_not_new() {
        let dir = unique_temp_dir("hidden");
        let archive = dir.join("archive");
        fs::create_dir_all(&archive).unwrap();
        fs::write(archive.join("old.mp4"), b"old").unwrap();
        let db = Mutex::new(Database::new(":memory:").unwrap());
        assert_eq!(look(&db, &dir, &["**/archive/**", "*.avi"]), (0, 0));

        fs::write(dir.join("new.mp4"), b"new").unwrap();
        assert_eq!(look(&db, &dir, &["*.avi"]), (1, 1), "the other one was never hidden");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Windows gives the letter of an unplugged drive to the next one
    #[test]
    fn videos_of_another_drive_in_the_same_place_are_not_new() {
        let dir = unique_temp_dir("other_drive");
        assert_eq!(disk_number(&dir) != 0, cfg!(windows));
        let db = Mutex::new(Database::new(":memory:").unwrap());
        assert_eq!(look(&db, &dir, &[]), (0, 0));
        let other_drive = "UPDATE WatchSeen SET size = size + 1 WHERE state = 'folder'";
        db.lock().unwrap().conn.execute(other_drive, []).unwrap();
        fs::write(dir.join("old.mp4"), b"old").unwrap();
        assert_eq!(look(&db, &dir, &[]), (0, 1));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_moved_in_brings_its_videos() {
        let dir = unique_temp_dir("folder");
        let folder = dir.join("Album.mp4").join("sub");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.mp4"), b"aa").unwrap();
        fs::write(folder.join("b.mkv"), b"bbb").unwrap();
        fs::write(folder.join("cover.jpg"), b"x").unwrap();
        for kind in [
            EventKind::Create(CreateKind::Folder),
            EventKind::Create(CreateKind::Any),
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
        ] {
            let event = Event {
                kind,
                paths: vec![dir.join("Album.mp4")],
                attrs: Default::default(),
            };
            let (tx, rx) = mpsc::channel();
            for (path, kind) in extract_detected_paths(&event) {
                tx.send(DetectedPath { path, kind }).unwrap();
            }
            let names = ingest(&dir, StabilityOptions::for_tests(), rx, |db| {
                db.count_files().unwrap() > 1
            });
            drop(tx);
            assert_eq!(names, ["a.mp4", "b.mkv"], "{kind:?}");
            fs::remove_file(dir.join("library.db")).unwrap();
        }
        // Windows reports this for every change inside the folder
        let event = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![dir.join("Album.mp4")],
            attrs: Default::default(),
        };
        assert!(extract_detected_paths(&event).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The last write can come right after another event for the same file
    #[test]
    fn a_change_right_after_the_import_is_not_dropped() {
        let dir = unique_temp_dir("grown");
        let path = dir.join("grown.mp4");
        fs::write(&path, b"half").unwrap();
        let (tx, rx) = mpsc::channel();
        let send = |kind| tx.send(DetectedPath { path: path.clone(), kind }).unwrap();
        send("created");
        let size = |db: &Database| {
            let files = db.get_files_with_metadata().unwrap();
            files.first().map(|f| f.file.size)
        };
        let grown = std::cell::Cell::new(false);
        let names = ingest(&dir, StabilityOptions::for_tests(), rx, |db| {
            if size(db) == Some(4) && !grown.replace(true) {
                send("modified");
                thread::sleep(Duration::from_millis(5));
                fs::write(&path, b"complete").unwrap();
                send("modified");
            }
            size(db) == Some(8)
        });
        assert_eq!(names, ["grown.mp4"]);
        let db = Database::new(dir.join("library.db").to_str().unwrap()).unwrap();
        assert_eq!(size(&db), Some(8));
    }

    /// Copying a folder reports the folder and also each file in it
    #[test]
    fn a_copied_folder_takes_each_video_once() {
        let dir = unique_temp_dir("copied");
        let folder = dir.join("Album");
        fs::create_dir_all(&folder).unwrap();
        let (tx, rx) = mpsc::channel();
        let send = |path: PathBuf| tx.send(DetectedPath { path, kind: "created" }).unwrap();
        send(folder.clone());
        for name in ["a.mp4", "b.mp4"] {
            fs::write(folder.join(name), name).unwrap();
            send(folder.join(name));
        }
        // Taken last, so by then the folder's own videos have had their turn
        fs::create_dir_all(dir.join("Later")).unwrap();
        fs::write(dir.join("Later").join("z.mp4"), "z").unwrap();
        send(dir.join("Later"));
        let names = ingest(&dir, StabilityOptions::for_tests(), rx, |db| {
            db.count_files().unwrap() > 2
        });
        assert_eq!(names, ["a.mp4", "b.mp4", "z.mp4"]);
        let db = Database::new(dir.join("library.db").to_str().unwrap()).unwrap();
        let jobs = db
            .list_jobs_with_status(&["queued", "running", "completed", "failed", "cancelled"])
            .unwrap();
        assert_eq!(jobs.len(), 3, "one fingerprint job per video: {jobs:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_duplicate_debounces_same_path() {
        let mut recent = VecDeque::new();
        let window = default_debounce_window;
        assert!(!is_duplicate(&mut recent, "/a/b.mp4", window));
        assert!(is_duplicate(&mut recent, "/a/b.mp4", window));
        assert!(!is_duplicate(&mut recent, "/a/c.mp4", window));
    }

    /// Waits for the watcher; the limit is only for a test that fails
    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Runs `ingest_worker` on a folder whose settings the test can break
    fn with_ingest_worker(
        label: &str,
        test: impl FnOnce(&Path, &SessionFlags, &Arc<Mutex<Database>>, &mpsc::Sender<DetectedPath>),
    ) {
        let dir = unique_temp_dir(label);
        let videos = dir.join("videos");
        fs::create_dir_all(&videos).unwrap();
        fs::write(dir.join("settings.json"), "{}").unwrap();
        let db = Database::new(dir.join("library.db").to_str().unwrap()).unwrap();
        let db = Arc::new(Mutex::new(db));
        let queue = Arc::new(TaskQueue::with_concurrency(1));
        queue.bind_database(Arc::clone(&db)).unwrap();
        let flags = SessionFlags::default();
        let options = WatcherOptions {
            stability: StabilityOptions::for_tests(),
            debounce_window: Duration::from_millis(20),
            settings_dir: Some(dir.clone()),
            settings_retry_delay: Duration::from_millis(50),
            pipeline_override: Some(PipelineOptions {
                enable_scrape: false,
                enable_move: false,
                enable_preview: false,
            }),
        };
        let (tx, rx) = mpsc::channel();
        let worker = {
            let (flags, db) = (flags.clone(), Arc::clone(&db));
            let folders = vec![videos.to_string_lossy().to_string()];
            thread::spawn(move || {
                let suppressions = Arc::new(PathSuppression::default());
                ingest_worker(rx, flags, folders, None, db, suppressions, queue, options)
            })
        };
        test(&dir, &flags, &db, &tx);
        flags.stop.store(true, Ordering::SeqCst);
        worker.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    fn add_videos(dir: &Path, names: std::ops::Range<usize>) -> Vec<PathBuf> {
        let add = |n| {
            let path = dir.join("videos").join(format!("{n}.mp4"));
            fs::write(&path, format!("video {n}")).unwrap();
            path
        };
        names.map(add).collect()
    }

    /// Videos that wait for the user, who then says yes
    fn answer_for(paths: &[PathBuf], flags: &SessionFlags, db: &Arc<Mutex<Database>>) {
        let guard = db.lock().unwrap();
        for path in paths {
            guard.remember_watched(&path.to_string_lossy(), 7, "waiting").unwrap();
        }
        flags.import_waiting.store(true, Ordering::SeqCst);
    }

    #[test]
    fn an_answer_is_not_used_for_videos_that_came_after_it() {
        with_ingest_worker("later_videos", |dir, flags, db, _| {
            let folders = [dir.join("videos").to_string_lossy().to_string()];
            let imported_and_waiting = || {
                let guard = db.lock().unwrap();
                let waiting = guard.waiting_videos(&folders).unwrap().len();
                (guard.count_files().unwrap(), waiting)
            };
            thread::sleep(Duration::from_millis(200));
            fs::write(dir.join("settings.json"), "{broken").unwrap();
            answer_for(&add_videos(dir, 0..2), flags, db);
            eventually("the status tells", || lock_text(&flags.settings_problem).is_some());
            // More than are taken in without asking
            add_videos(dir, 2..62);

            fs::write(dir.join("settings.json"), "{}").unwrap();
            eventually("the two are imported", || imported_and_waiting().0 >= 2);
            thread::sleep(Duration::from_millis(500));
            assert_eq!(imported_and_waiting(), (2, 60));
        });
    }

    #[test]
    fn a_short_break_leaves_none_of_the_answered_videos_behind() {
        with_ingest_worker("short_break", |dir, flags, db, _| {
            let count = || db.lock().unwrap().count_files().unwrap();
            thread::sleep(Duration::from_millis(200));
            answer_for(&add_videos(dir, 0..14), flags, db);
            eventually("some are imported", || count() >= 3);
            fs::write(dir.join("settings.json"), "{broken").unwrap();
            eventually("the status tells", || lock_text(&flags.settings_problem).is_some());
            fs::write(dir.join("settings.json"), "{}").unwrap();
            eventually("all are imported", || count() == 14);
        });
    }

    #[test]
    fn videos_that_arrive_while_the_settings_are_broken_are_taken_in_afterwards() {
        with_ingest_worker("broken_settings", |dir, flags, db, tx| {
            let settings = dir.join("settings.json");
            let arrive = |name: &str| {
                let path = dir.join("videos").join(name);
                fs::write(&path, name).unwrap();
                tx.send(DetectedPath { path, kind: "created" }).unwrap();
            };
            let count = || db.lock().unwrap().count_files().unwrap();
            let problem = || lock_text(&flags.settings_problem).clone();
            arrive("before.mp4");
            eventually("the first video", || count() == 1);
            assert_eq!(problem(), None);

            fs::write(&settings, "{broken").unwrap();
            arrive("during.mp4");
            eventually("the status tells", || problem().is_some());
            assert!(problem().unwrap().contains("補收"));
            thread::sleep(Duration::from_millis(200));
            assert_eq!(count(), 1, "its exclude rules are not known");

            fs::write(&settings, "{}").unwrap();
            eventually("the video is caught up on", || count() == 2);
            assert_eq!(problem(), None);
        });
    }

    #[test]
    fn the_watcher_starts_once_broken_settings_are_repaired() {
        let dir = unique_temp_dir("repaired_settings");
        let videos = dir.join("videos");
        fs::create_dir_all(&videos).unwrap();
        let store = crate::settings::SettingsStore::new(&dir);
        let watch = AppSettings {
            watch_on_startup: true,
            scan_directories: vec![videos.to_string_lossy().to_string()],
            ..AppSettings::default()
        };
        for (repaired, starts) in [(watch, true), (AppSettings::default(), false)] {
            fs::write(dir.join("settings.json"), "{broken").unwrap();
            let manager = WatcherManager::new();
            let db = Arc::new(Mutex::new(Database::new(":memory:").unwrap()));
            let queue = Arc::new(TaskQueue::with_concurrency(1));
            let options = WatcherOptions {
                settings_retry_delay: Duration::from_millis(20),
                ..WatcherOptions::default()
            };
            thread::scope(|threads| {
                threads.spawn(|| {
                    let load = || store.load();
                    manager.start_when_settings_can_be_read(load, None, db, queue, options, || {})
                });
                eventually("the reason", || manager.status().problem.is_some());
                store.save(&repaired).unwrap();
            });
            assert_eq!(manager.is_running(), starts);
            assert_eq!(manager.status().problem, None, "the file is fine now");
            manager.stop().unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
