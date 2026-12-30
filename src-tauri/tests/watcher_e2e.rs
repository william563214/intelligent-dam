//! Watcher end-to-end: notify → stability → ingest → queue (#36).
//!
//! Lives under `tests/` so Windows harnesses pick up Common-Controls v6 via
//! `cargo:rustc-link-arg-tests` (see build.rs). Requires `--features test-support`.

use fs4::FileExt;
use intelligent_dam_lib::test_support::{
    backfill_media_info, get_all_files, write_phashes, AppSettings, Database, FileMediaInfoUpdate, JobRow, PipelineOptions, TaskQueue, WatcherManager,
    WatcherOptions,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Kill the pause-writer child if a mid-test panic skips `wait` (Refs #93).
/// After a successful `wait` the PID may be reused; Drop must not kill blindly.
struct KillChildOnDrop(Child);

impl Drop for KillChildOnDrop {
    fn drop(&mut self) {
        match self.0.try_wait() {
            Ok(Some(_)) => {}
            _ => {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
}

#[allow(non_upper_case_globals)]
const poll_interval: Duration = Duration::from_millis(25);

#[allow(non_upper_case_globals)]
const ingest_timeout: Duration = Duration::from_secs(20);

/// Longer than a video needs to be found and taken
#[allow(non_upper_case_globals)]
const quiet_time: Duration = Duration::from_millis(1500);

#[allow(non_upper_case_globals)]
const first_phash: &str = "0f0f0f0f0f0f0f0f";

struct Fixture {
    temp: tempfile::TempDir,
    watch_dir: PathBuf,
    db: Arc<Mutex<Database>>,
    /// Kept alive so bind_database / enqueue share one queue for the session
    queue: Arc<TaskQueue>,
    watcher: WatcherManager,
}

impl Fixture {
    fn new(label: &str) -> Self {
        Self::with_options(label, WatcherOptions::for_tests())
    }

    /// Auto-pipeline on (non-noop) so watcher enqueues pipeline after phash.
    fn with_auto_pipeline(label: &str) -> Self {
        let mut opts = WatcherOptions::for_tests();
        opts.pipeline_override = Some(PipelineOptions {
            enable_scrape: true,
            enable_move: false,
            enable_preview: false,
        });
        Self::with_options(label, opts)
    }

    fn with_options(label: &str, options: WatcherOptions) -> Self {
        let fx = Self::closed(label);
        let status = fx
            .watcher
            .start_for_test(
                vec![fx.watch_dir.clone()],
                Arc::clone(&fx.db),
                Arc::clone(&fx.queue),
                options,
            )
            .expect("start watcher");
        assert!(status.running);
        assert_eq!(status.watched_paths.len(), 1);
        // Event-driven ready: watcher reports running (no fixed sleep as assertion)
        assert!(wait_until(Duration::from_secs(2), || fx.watcher.is_running()));
        fx
    }

    /// Nothing has ever been watched
    fn closed(label: &str) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let watch_dir = temp.path().join("watch");
        fs::create_dir_all(&watch_dir).expect("mkdir watch");
        // macOS reports real paths, and the temp folder is behind a link
        #[cfg(target_os = "macos")]
        let watch_dir = watch_dir.canonicalize().expect("real path");
        let db_path = temp.path().join(format!("{label}.db"));
        let db = Database::new(db_path.to_str().expect("utf8")).expect("db");
        let db = Arc::new(Mutex::new(db));
        let queue = Arc::new(TaskQueue::with_concurrency(1));
        Self {
            temp,
            watch_dir,
            db,
            queue,
            watcher: WatcherManager::new(),
        }
    }

    /// The folder was watched before: `first.mp4` arrived meanwhile, then the program closed
    fn watched_before(label: &str) -> Self {
        let fx = Self::closed(label);
        fx.open();
        fx.add("first.mp4", first_phash);
        assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 1));
        fx.close();
        fx
    }

    /// The program opens with "watch on startup" turned on
    fn open(&self) {
        self.open_with(&[&self.watch_dir], WatcherOptions::for_tests());
    }

    fn open_with(&self, folders: &[&Path], options: WatcherOptions) {
        let settings = AppSettings {
            watch_on_startup: true,
            scan_directories: folders.iter().map(|f| f.display().to_string()).collect(),
            ..AppSettings::default()
        };
        self.launch(&settings, options);
    }

    fn launch(&self, settings: &AppSettings, options: WatcherOptions) {
        // Else macOS still reports what happened just before the start as something new
        if cfg!(target_os = "macos") {
            thread::sleep(quiet_time);
        }
        let (db, queue) = (Arc::clone(&self.db), Arc::clone(&self.queue));
        self.watcher
            .start_on_launch(settings, None, db, queue, options);
    }

    /// The program closes after its queue is done
    fn close(&self) {
        self.queue.drain_for_test().expect("drain");
        self.watcher.stop().expect("close");
    }

    /// Opens, leaves the watcher time to take whatever it wants, and closes again
    fn open_for_a_while(&self) {
        self.open();
        thread::sleep(quiet_time);
        self.close();
    }

    /// A finished video whose picture gives `phash`
    fn add(&self, name: &str, phash: &str) {
        let path = self.path(name);
        fs::write(format!("{}.phash", path.display()), phash).expect("sidecar");
        fs::write(&path, format!("video {name}")).expect("write");
    }

    fn waiting(&self) -> usize {
        self.watcher.status_with_waiting(&self.db).expect("status").waiting
    }

    /// Every job there has ever been
    fn all_jobs(&self) -> Vec<JobRow> {
        self.db
            .lock()
            .expect("lock")
            .list_jobs_with_status(&["queued", "running", "succeeded", "failed", "cancelled"])
            .expect("jobs")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.watch_dir.join(name)
    }

    fn file_count(&self) -> usize {
        get_all_files(&self.db).expect("list").len()
    }

    fn queued_job_count(&self) -> usize {
        self.db
            .lock()
            .expect("lock")
            .list_jobs_with_status(&["queued", "running"])
            .expect("jobs")
            .len()
    }

    fn has_file_named(&self, name: &str) -> bool {
        get_all_files(&self.db).expect("list").iter().any(|f| {
            Path::new(&f.file.path)
                .file_name()
                .and_then(|n| n.to_str())
                == Some(name)
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.watcher.stop();
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if pred() {
            return true;
        }
        thread::sleep(poll_interval);
    }
    false
}

fn write_chunked(path: &Path, chunks: usize, chunk_bytes: usize, pause: Duration) {
    let mut file = File::create(path).expect("create");
    for i in 0..chunks {
        let byte = (i as u8).wrapping_add(1);
        file.write_all(&vec![byte; chunk_bytes]).expect("write");
        file.flush().expect("flush");
        if i + 1 < chunks {
            thread::sleep(pause);
        }
    }
}

/// #54: a file that is still open after a while is listed, but only read when it is done,
/// also when its size was final from the start
#[test]
fn a_file_accepted_while_it_was_open_is_read_when_it_is_done() {
    for mode in [None, Some("same-size")] {
        let mut opts = WatcherOptions::for_tests();
        opts.stability.held_degrade_after = Duration::from_millis(250);
        opts.stability.timeout = Duration::from_secs(12);
        let fx = Fixture::with_options("partial_update", opts);

        let dest = fx.path("partial-update.mp4");
        let half = 512u64;
        let sidecar = PathBuf::from(format!("{}.phash", dest.display()));
        fs::write(&sidecar, "aaaaaaaaaaaaaaaa").expect("partial sidecar");

        let mut writer = KillChildOnDrop(
            Command::new(env!("CARGO_BIN_EXE_idam_pause_writer"))
                .args([dest.to_str().expect("utf8 dest"), &half.to_string()])
                .args(mode)
                .spawn()
                .expect("spawn pause writer"),
        );
        assert!(
            wait_until(ingest_timeout, || fx.file_count() == 1),
            "listed during the pause"
        );
        let partial = get_all_files(&fx.db).expect("list").remove(0).file;
        assert_eq!(partial.size, half);
        thread::sleep(quiet_time);
        assert_eq!(fx.all_jobs().len(), 0, "nothing is read from half a file");

        fs::write(&sidecar, "bbbbbbbbbbbbbbbb").expect("final sidecar");
        fs::write(dest.with_extension("go"), b"1").expect("let the writer go on");
        let status = writer.0.wait().expect("writer wait");
        assert!(status.success(), "pause writer exit {status}");

        assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 1), "{mode:?}");
        fx.queue.drain_for_test().expect("drain");
        let files = get_all_files(&fx.db).expect("list");
        assert_eq!(files.len(), 1, "must not duplicate Files rows");
        let done = &files[0].file;
        assert_eq!(done.id, partial.id);
        assert_eq!(done.size, if mode.is_some() { half } else { half * 2 });
        assert_eq!(done.phash.as_deref(), Some("bbbbbbbbbbbbbbbb"));
    }
}

/// The folder goes away like a drive that is unplugged, and comes back
#[test]
fn watching_goes_on_when_a_lost_folder_is_back() {
    let fx = Fixture::watched_before("lost");
    let other = fx.temp.path().join("other");
    fs::create_dir_all(&other).expect("mkdir");
    fx.open_with(&[&fx.watch_dir, &other], WatcherOptions::for_tests());
    assert_eq!(fx.watcher.status().problem, None);

    let away = fx.temp.path().join("unplugged");
    fs::rename(&fx.watch_dir, &away).expect("unplug");
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_some()));
    let status = fx.watcher.status();
    let problem = status.problem.expect("says why");
    assert!(problem.contains(&fx.watch_dir.display().to_string()), "{problem}");
    assert!(!problem.contains(&other.display().to_string()), "{problem}");
    assert!(status.running, "the other folder is still watched");

    fs::write(away.join("meanwhile.mp4"), b"added elsewhere").expect("write");
    fs::rename(&away, &fx.watch_dir).expect("plug in");
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_none()));
    assert!(fx.watcher.is_running());
    assert!(wait_until(ingest_timeout, || fx.has_file_named("meanwhile.mp4")));
    fx.add("later.mp4", "1111111111111111");
    assert!(wait_until(ingest_timeout, || fx.has_file_named("later.mp4")));

    // Not started again behind the user's back
    fs::rename(&fx.watch_dir, &away).expect("unplug");
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_some()));
    fx.watcher.stop().expect("stop");
    fs::rename(&away, &fx.watch_dir).expect("plug in");
    thread::sleep(quiet_time);
    assert!(!fx.watcher.is_running());
    assert_eq!(fx.watcher.status().problem, None);
}

/// Another folder, watched beside `watch_dir`
fn second_folder(fx: &Fixture) -> PathBuf {
    let folder = fx.temp.path().join("other");
    fs::create_dir_all(&folder).expect("mkdir");
    folder
}

fn lose_and_find_again(fx: &Fixture, folder: &Path) {
    let away = fx.temp.path().join("unplugged");
    fs::rename(folder, &away).expect("unplug");
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_some()));
    fs::rename(&away, folder).expect("plug in");
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_none()));
}

/// Writes a file whose size does not change any more, and keeps it open until told
fn open_writer(fx: &Fixture, dest: &Path) -> KillChildOnDrop {
    fs::write(format!("{}.phash", dest.display()), "bbbbbbbbbbbbbbbb").expect("sidecar");
    let writer = Command::new(env!("CARGO_BIN_EXE_idam_pause_writer"))
        .args([dest.to_str().expect("utf8 dest"), "512", "same-size"])
        .spawn()
        .expect("spawn pause writer");
    let writer = KillChildOnDrop(writer);
    assert!(wait_until(ingest_timeout, || fx.file_count() == 1), "listed while open");
    assert_eq!(fx.all_jobs().len(), 0);
    writer
}

fn finish(writer: &mut KillChildOnDrop, dest: &Path) {
    fs::write(dest.with_extension("go"), b"1").expect("let the writer go on");
    assert!(writer.0.wait().expect("writer wait").success());
}

fn listing_open_files() -> WatcherOptions {
    let mut options = WatcherOptions::for_tests();
    options.stability.held_degrade_after = Duration::from_millis(250);
    options.pipeline_override = Some(PipelineOptions {
        enable_scrape: true,
        enable_move: false,
        enable_preview: false,
    });
    options
}

/// The other folder comes back while the file is open, or after it was closed but before
/// the watcher looked at it again
#[test]
fn a_file_being_written_survives_the_reconnect_of_another_folder() {
    for done_before in [false, true] {
        let fx = Fixture::closed("reconnect");
        let other = second_folder(&fx);
        let mut options = listing_open_files();
        options.retry_delay = Duration::from_secs(3);
        fx.open_with(&[&fx.watch_dir, &other], options);
        let dest = fx.path("download.mp4");
        let mut writer = open_writer(&fx, &dest);
        if done_before {
            finish(&mut writer, &dest);
            lose_and_find_again(&fx, &other);
        } else {
            lose_and_find_again(&fx, &other);
            finish(&mut writer, &dest);
        }
        let taken = wait_until(ingest_timeout, || fx.all_jobs().len() == 2);
        assert!(taken, "phash and pipeline, {done_before}: {:?}", fx.all_jobs());
        thread::sleep(quiet_time);
        assert_eq!(fx.all_jobs().len(), 2, "once");
    }
}

#[test]
fn a_file_being_written_when_the_program_closed_is_taken_at_the_next_start() {
    let fx = Fixture::with_options("closed_while_open", listing_open_files());
    let dest = fx.path("download.mp4");
    let mut writer = open_writer(&fx, &dest);
    fx.close();
    finish(&mut writer, &dest);

    fx.open_with(&[&fx.watch_dir], listing_open_files());
    let taken = wait_until(ingest_timeout, || fx.all_jobs().len() == 2);
    assert!(taken, "phash and pipeline: {:?}", fx.all_jobs());
    fx.close();
    let row = get_all_files(&fx.db).expect("list").remove(0).file;
    assert_eq!(row.phash.as_deref(), Some("bbbbbbbbbbbbbbbb"));

    fx.open_with(&[&fx.watch_dir], listing_open_files());
    thread::sleep(quiet_time);
    assert_eq!(fx.all_jobs().len(), 2, "once");
}

/// By a scan while nothing was watched, with or without phash. Then the user may move it
#[test]
fn a_file_the_user_scanned_meanwhile_is_left_alone() {
    for (with_phash, moved) in [(true, false), (false, false), (true, true), (false, true)] {
        let fx = Fixture::with_options("scanned", listing_open_files());
        let other = second_folder(&fx);
        let mut dest = fx.path("download.mp4");
        let mut writer = open_writer(&fx, &dest);
        fx.close();
        finish(&mut writer, &dest);
        {
            let db = fx.db.lock().expect("lock");
            let meta = dest.metadata().expect("meta");
            let mtime = meta.modified().expect("mtime");
            let mtime = mtime.duration_since(std::time::UNIX_EPOCH).expect("epoch").as_secs();
            let (path, mtime) = (dest.to_str().expect("utf8"), Some(mtime as i64));
            let (id, _) = db.upsert_file_with_mtime(path, meta.len(), None, mtime).expect("scan");
            if with_phash {
                write_phashes(&db, &[(id, Some("bbbbbbbbbbbbbbbb".into()))], None, 4).expect("phash");
            } else {
                let media_probed_mtime = mtime;
                let read = FileMediaInfoUpdate { mtime, media_probed_mtime, ..Default::default() };
                db.update_file_media_info(id, &read).expect("media info");
            }
            if moved {
                let own = other.join("My own name.mp4");
                fs::rename(&dest, &own).expect("move");
                db.heal_moved_path(id, path, own.to_str().expect("utf8")).expect("move");
                dest = own;
            }
        }
        for _ in 0..2 {
            fx.open_with(&[&fx.watch_dir, &other], listing_open_files());
            thread::sleep(quiet_time);
            assert_eq!(fx.all_jobs().len(), 0, "{with_phash} {moved}");
            fx.close();
        }
        let row = get_all_files(&fx.db).expect("list").remove(0).file;
        assert_eq!(row.phash.is_some(), with_phash);
        assert!(Path::new(&row.path).ends_with(dest.file_name().expect("name")));
    }
}

/// The user completes the media info of the library before the watcher took the file, which
/// is open or was closed while the program was. Needs ffprobe or a stand-in to say anything
#[test]
fn completing_media_info_does_not_stand_for_handling_a_file() {
    for closed in [false, true] {
        let fx = Fixture::with_options("backfill", listing_open_files());
        let mut file = File::create(fx.path("download.mp4")).expect("create");
        FileExt::try_lock(&file).expect("lock");
        file.write_all(b"all of it").expect("write");
        assert!(wait_until(ingest_timeout, || fx.file_count() == 1), "listed while open");
        if closed {
            fx.close();
            drop(file);
            backfill_media_info(&fx.db, None).expect("backfill");
            fx.open_with(&[&fx.watch_dir], listing_open_files());
        } else {
            backfill_media_info(&fx.db, None).expect("backfill");
            assert_eq!(fx.all_jobs().len(), 0);
            drop(file);
        }
        let taken = wait_until(ingest_timeout, || fx.all_jobs().len() == 2);
        assert!(taken, "phash and pipeline, {closed}: {:?}", fx.all_jobs());
    }
}

#[test]
fn videos_called_off_while_their_folder_is_away_stay_out() {
    let fx = Fixture::closed("call_off_away");
    let holder = fx.temp.path().join("holder");
    let folder = holder.join("nas");
    fs::create_dir_all(&folder).expect("mkdir");
    for i in 0..10 {
        fs::write(folder.join(format!("old-{i}.mp4")), format!("video {i}")).expect("write");
    }
    let mut options = WatcherOptions::for_tests();
    options.stability.missing_grace = Duration::from_millis(100);
    fx.open_with(&[&folder], options);
    assert!(wait_until(ingest_timeout, || fx.waiting() == 10));
    fx.watcher.answer_waiting(&fx.db, true).expect("yes");
    assert!(wait_until(ingest_timeout, || fx.file_count() > 0));

    // See the_answer_is_kept_while_the_folder_itself_is_away
    let away = fx.temp.path().join("unplugged");
    let drive = if cfg!(windows) { &folder } else { &holder };
    assert!(wait_until(ingest_timeout, || fs::rename(drive, &away).is_ok()));
    thread::sleep(Duration::from_secs(3));
    let taken = fx.file_count();
    assert!(taken < 10, "must be early");
    fx.watcher.answer_waiting(&fx.db, false).expect("no");
    assert!(wait_until(ingest_timeout, || fs::rename(&away, drive).is_ok()));
    assert!(wait_until(ingest_timeout, || fx.watcher.status().problem.is_none()));
    thread::sleep(quiet_time * 3);
    assert_eq!((fx.file_count(), fx.waiting()), (taken, 0));
}

/// The folder of the videos the user said yes to is away. A network drive may also answer
/// with another error than "not found"
#[test]
fn the_answer_is_kept_while_the_folder_itself_is_away() {
    for denied in [false, true] {
        if denied && !cfg!(unix) {
            continue;
        }
        let fx = Fixture::closed("own_folder");
        let holder = fx.watch_dir.join("holder");
        let folder = holder.join("nas");
        fs::create_dir_all(&folder).expect("mkdir");
        for i in 0..20 {
            fs::write(folder.join(format!("old-{i}.mp4")), format!("video {i}")).expect("write");
        }
        let mut options = WatcherOptions::for_tests();
        options.stability.missing_grace = Duration::from_millis(100);
        fx.open_with(&[&folder], options);
        assert!(wait_until(ingest_timeout, || fx.waiting() == 20));
        fx.watcher.answer_waiting(&fx.db, true).expect("yes");
        assert!(wait_until(ingest_timeout, || fx.file_count() > 0));

        let away = fx.watch_dir.join("unplugged");
        // Windows keeps the parents of a watched folder in place, and a folder while one of
        // its files is open. macOS reports a watched folder that is renamed back as new
        let drive = if cfg!(windows) { &folder } else { &holder };
        let rename = |from: &Path, to: &Path| {
            assert!(wait_until(ingest_timeout, || fs::rename(from, to).is_ok()), "{from:?}");
        };
        let allow = |allowed: bool| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if allowed { 0o755 } else { 0o000 };
                fs::set_permissions(&holder, fs::Permissions::from_mode(mode)).expect("chmod");
            }
            let _ = allowed;
        };
        if denied { allow(false) } else { rename(drive, &away) }
        thread::sleep(Duration::from_secs(4));
        let lost = fx.watcher.status().problem.is_some();
        if denied { allow(true) } else { rename(&away, drive) }
        assert!(lost, "{denied}");
        assert!(fx.file_count() < 20, "must be early");
        wait_until(ingest_timeout * 2, || fx.file_count() == 20);
        assert_eq!((fx.file_count(), fx.waiting()), (20, 0), "{denied}");
    }
}

/// macOS repeats "created" with a later change. The queue is stopped here, so the first
/// jobs are still there
#[test]
fn a_file_that_is_reported_twice_is_queued_once() {
    let fx = Fixture::with_auto_pipeline("twice");
    let (path, elsewhere) = (fx.path("video.mp4"), fx.temp.path().join("video.mp4"));
    fs::write(&path, b"a finished video").expect("write");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 2));
    fs::rename(&path, &elsewhere).expect("away");
    thread::sleep(quiet_time);
    fs::rename(&elsewhere, &path).expect("back");
    thread::sleep(quiet_time * 2);
    assert_eq!(fx.all_jobs().len(), 2);

    // Another content is read again
    fs::write(&elsewhere, b"a finished video that is longer").expect("write");
    fs::rename(&elsewhere, &path).expect("replace");
    assert!(wait_until(ingest_timeout, || fx.all_jobs().len() > 2));
}

/// More than the watcher takes without asking, and old videos the user said yes to
#[test]
fn a_reconnect_does_not_interrupt_a_batch() {
    let quick = || {
        let mut options = WatcherOptions::for_tests();
        options.stability.poll_interval = Duration::from_millis(30);
        options.stability.stable_checks = 2;
        options
    };
    let fx = Fixture::watched_before("batch");
    let other = second_folder(&fx);
    fx.open_with(&[&fx.watch_dir, &other], quick());
    let staging = fx.temp.path().join("staging");
    fs::create_dir_all(&staging).expect("staging");
    for i in 0..60 {
        fs::write(staging.join(format!("{i}.mp4")), format!("video {i}")).expect("write");
    }
    fs::rename(&staging, fx.path("Album")).expect("move in");
    assert!(wait_until(ingest_timeout, || fx.file_count() > 2));
    lose_and_find_again(&fx, &other);
    assert!(fx.file_count() < 9, "must be early: {}", fx.file_count());
    assert!(wait_until(ingest_timeout * 3, || fx.file_count() == 61 || fx.waiting() > 0));
    assert_eq!((fx.file_count(), fx.waiting()), (61, 0));

    let fx = Fixture::closed("answered");
    let other = second_folder(&fx);
    for i in 0..20 {
        fs::write(fx.path(&format!("old-{i}.mp4")), format!("video {i}")).expect("write");
    }
    fx.open_with(&[&fx.watch_dir, &other], quick());
    assert!(wait_until(ingest_timeout, || fx.waiting() == 20));
    fx.watcher.answer_waiting(&fx.db, true).expect("yes");
    assert!(wait_until(ingest_timeout, || fx.file_count() > 1));
    lose_and_find_again(&fx, &other);
    assert!(wait_until(ingest_timeout, || fx.file_count() == 20), "{} waiting", fx.waiting());
}

#[test]
fn stopping_after_a_reconnect_still_cancels_earlier_work() {
    let fx = Fixture::with_auto_pipeline("reconnect_stop");
    fs::write(fx.path("waiting.mp4"), b"waiting-stub-payload").expect("write");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 2));
    lose_and_find_again(&fx, &fx.watch_dir);
    fx.watcher.stop().expect("stop");
    fx.queue.drain_for_test().expect("drain");
    let states: Vec<_> = fx.all_jobs().into_iter().map(|job| job.status).collect();
    assert_eq!(states, ["cancelled", "cancelled"]);
}

/// Like a live stream: open all the time, with a pause between two writes that is longer
/// than between two looks, and shorter than the wait for open files
#[test]
fn a_file_written_now_and_then_does_not_hold_up_the_others() {
    for listed_after in [Duration::from_millis(1500), Duration::ZERO] {
        let mut options = WatcherOptions::for_tests();
        options.stability.held_degrade_after = listed_after;
        options.stability.timeout = Duration::from_secs(30);
        // At the first look ever, everything there is left to the user
        let fx = Fixture::watched_before("stream");
        fx.open_with(&[&fx.watch_dir], options);
        let stop = Arc::new(Mutex::new(false));
        let writer = {
            let (stop, path) = (Arc::clone(&stop), fx.path("stream.mkv"));
            thread::spawn(move || {
                let mut file = File::create(path).expect("create");
                FileExt::try_lock(&file).expect("lock");
                while !*stop.lock().expect("stop") {
                    file.write_all(b"more").expect("write");
                    thread::sleep(Duration::from_millis(900));
                }
            })
        };
        for i in 0..8 {
            let name = format!("finished-{i}.mp4");
            fs::write(fx.path(&name), &name).expect("write");
            let taken = wait_until(Duration::from_secs(10), || fx.has_file_named(&name));
            assert!(taken, "{name} waits for the stream, {listed_after:?}");
            thread::sleep(Duration::from_millis(300));
        }
        assert!(!fx.has_file_named("stream.mkv"));
        *stop.lock().expect("stop") = true;
        writer.join().expect("writer");
        assert!(wait_until(ingest_timeout, || fx.has_file_named("stream.mkv")));
    }
}

/// A file that was looked at too early must not wait for the next one that is not complete
#[test]
fn a_file_that_is_looked_at_again_does_not_wait_for_a_growing_one() {
    let mut options = WatcherOptions::for_tests();
    options.stability.timeout = Duration::from_secs(30);
    options.retry_delay = Duration::from_millis(1500);
    let fx = Fixture::watched_before("early");
    // Empty when the program opens, so it is set aside at once
    fs::write(fx.path("early.mp4"), b"").expect("write");
    fx.open_with(&[&fx.watch_dir], options);
    thread::sleep(Duration::from_millis(500));
    fs::write(fx.path("early.mp4"), b"now it has").expect("write");
    // Its events are over when the worker begins to wait for the growing one
    thread::sleep(Duration::from_millis(500));
    let stop = Arc::new(Mutex::new(false));
    let writer = {
        let (stop, path) = (Arc::clone(&stop), fx.path("growing.mkv"));
        thread::spawn(move || {
            while !*stop.lock().expect("stop") {
                let mut file = File::options().create(true).append(true).open(&path).expect("open");
                file.write_all(b"more").expect("write");
                thread::sleep(poll_interval);
            }
        })
    };
    let taken = wait_until(Duration::from_secs(15), || fx.has_file_named("early.mp4"));
    *stop.lock().expect("stop") = true;
    writer.join().expect("writer");
    assert!(taken);
}

/// Like a recording that runs for hours and opens its file for every write
#[test]
fn a_growing_file_does_not_hold_up_the_others() {
    let mut opts = WatcherOptions::for_tests();
    opts.stability.timeout = Duration::from_secs(2);
    let fx = Fixture::with_options("recording", opts);
    let recording = fx.path("recording.mkv");
    let stop = Arc::new(Mutex::new(false));
    let writer = {
        let (stop, recording) = (Arc::clone(&stop), recording.clone());
        thread::spawn(move || {
            while !*stop.lock().expect("stop") {
                let mut options = fs::OpenOptions::new();
                let file = options.create(true).append(true).open(&recording);
                file.expect("open").write_all(b"more").expect("append");
                thread::sleep(Duration::from_millis(50));
            }
        })
    };
    // Enough events for many waits
    thread::sleep(Duration::from_secs(3));
    for name in ["finished-1.mp4", "finished-2.mp4"] {
        fs::write(fx.path(name), name).expect("write");
        let taken = wait_until(Duration::from_secs(5), || fx.has_file_named(name));
        assert!(taken, "{name} waits for the recording");
    }
    assert!(!fx.has_file_named("recording.mkv"));
    *stop.lock().expect("stop") = true;
    writer.join().expect("writer");
    assert!(wait_until(ingest_timeout, || fx.has_file_named("recording.mkv")));
    let size = recording.metadata().expect("size").len();
    let files = get_all_files(&fx.db).expect("list");
    assert!(files.iter().any(|f| f.file.size == size), "complete");
}

#[test]
fn paused_then_resumed_write_ingests_only_after_completion() {
    // Pause longer than for_watcher_e2e stability (~500ms) while a *child*
    // process holds the write handle (+ advisory lock). Same-process flock on
    // macOS is process-scoped so a same-thread writer made the probe Free and
    // ingested size 512 mid-pause (#93 / #68). Cross-process lock keeps Held.
    let fx = Fixture::new("pause_resume");
    let dest = fx.path("pause-resume.mp4");
    let half = 512usize;
    let total = half * 2;
    let mid = dest.with_extension("mid");
    let _ = fs::remove_file(&mid);

    let mut writer = KillChildOnDrop(
        Command::new(env!("CARGO_BIN_EXE_idam_pause_writer"))
            .args([dest.to_str().expect("utf8 dest"), &half.to_string()])
            .spawn()
            .expect("spawn cross-process pause writer"),
    );

    assert!(
        wait_until(ingest_timeout, || mid.exists()),
        "writer should reach mid-pause"
    );
    let pause_started = Instant::now();
    // Deadline anchored to when the parent observes mid.exists()
    // not to the child's mid-signal write itself
    let pause_deadline = pause_started + Duration::from_millis(1400);

    let mut samples = 0u32;
    while Instant::now() < pause_deadline {
        assert!(
            writer.0.try_wait().expect("writer poll").is_none(),
            "writer finished earlier than expected"
        );
        assert_eq!(
            fx.file_count(),
            0,
            "must not ingest during mid-write pause (sample {samples})"
        );
        samples += 1;
        thread::sleep(poll_interval);
    }
    assert!(samples >= 10, "need enough pause samples, got {samples}");
    fs::write(dest.with_extension("go"), b"1").expect("let the writer go on");

    let status = writer.0.wait().expect("writer wait");
    assert!(status.success(), "pause writer exit {status}");

    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("pause-resume.mp4")),
        "ingest only after true write completion"
    );
    let files = get_all_files(&fx.db).expect("list");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file.size, total as u64);
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "phash job after final ingest"
    );
}

/// Windows: only an open write handle (no LockFileEx) must block mid-pause ingest.
#[cfg(windows)]
#[test]
fn windows_paused_write_handle_only_blocks_until_complete() {
    let fx = Fixture::new("win_write_only");
    let dest = fx.path("win-write-only.mp4");
    let half = 512usize;
    let total = half * 2;
    let writer_done = Arc::new(Mutex::new(false));
    let mid_at = Arc::new(Mutex::new(None::<Instant>));
    let done_flag = Arc::clone(&writer_done);
    let mid_flag = Arc::clone(&mid_at);
    let dest_writer = dest.clone();

    let writer = thread::spawn(move || {
        let mut file = File::create(&dest_writer).expect("create");
        file.write_all(&vec![0x33u8; half]).expect("first half");
        file.flush().expect("flush half");
        // No try_lock — share probe alone must keep the gate waiting
        *mid_flag.lock().expect("mid") = Some(Instant::now());
        thread::sleep(Duration::from_millis(1800));
        file.write_all(&vec![0x44u8; half]).expect("second half");
        file.flush().expect("flush full");
        drop(file);
        *done_flag.lock().expect("done") = true;
    });

    assert!(
        wait_until(ingest_timeout, || mid_at.lock().expect("mid").is_some()),
        "writer mid-pause"
    );
    let pause_started = mid_at.lock().expect("mid").expect("writer mid_at");
    let pause_deadline = pause_started + Duration::from_millis(1400);
    while Instant::now() < pause_deadline {
        assert_eq!(fx.file_count(), 0, "must not ingest with write handle open");
        thread::sleep(poll_interval);
    }

    writer.join().expect("writer");
    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("win-write-only.mp4")),
        "ingest after write handle released"
    );
    let files = get_all_files(&fx.db).expect("list");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file.size, total as u64);
}

/// Windows: a read-only holder (preview / seeder style) must not block ingest.
#[cfg(windows)]
#[test]
fn windows_readonly_holder_still_ingests() {
    let fx = Fixture::new("win_ro_ingest");
    let dest = fx.path("win-ro.mp4");
    fs::write(&dest, b"readonly-holder-e2e-payload-bytes").expect("write");
    let reader = File::open(&dest).expect("read-only hold");

    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("win-ro.mp4")),
        "read-only holder must not block ingest"
    );
    drop(reader);
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "enqueue after readonly ingest"
    );
}

#[test]
fn chunked_write_waits_for_stability_then_ingests_and_enqueues() {
    let fx = Fixture::new("chunked");
    let dest = fx.path("growing.mp4");
    let writer_done = Arc::new(Mutex::new(false));
    let done_flag = Arc::clone(&writer_done);
    let dest_writer = dest.clone();

    let writer = thread::spawn(move || {
        // 25ms between chunks vs for_watcher_e2e 100ms x5 (~500ms) — clear margin
        write_chunked(
            &dest_writer,
            10,
            128,
            Duration::from_millis(25),
        );
        *done_flag.lock().expect("done") = true;
    });

    // While still growing assert no ingest yet (event-driven samples not fixed sleeps)
    let growth_deadline = Instant::now() + Duration::from_millis(200);
    let mut saw_empty_during_growth = false;
    while Instant::now() < growth_deadline {
        if !*writer_done.lock().expect("flag") {
            if fx.file_count() == 0 {
                saw_empty_during_growth = true;
            } else {
                panic!("ingested before write finished / stable");
            }
        }
        thread::sleep(poll_interval);
    }
    assert!(
        saw_empty_during_growth,
        "expected at least one empty-DB sample during growth"
    );

    writer.join().expect("writer");
    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("growing.mp4")),
        "file should ingest after stability"
    );
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "phash job should be enqueued after ingest"
    );
    let files = get_all_files(&fx.db).expect("list");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file.size, 10 * 128);
}

#[test]
fn multi_file_copy_ingests_all() {
    let fx = Fixture::new("multi");
    let names = ["a.mp4", "b.mp4", "c.mp4"];
    for (i, name) in names.iter().enumerate() {
        let path = fx.path(name);
        fs::write(&path, vec![0xAAu8; 64 + i * 16]).expect("copy stub");
    }

    assert!(
        wait_until(ingest_timeout, || fx.file_count() == names.len()),
        "all copied videos should ingest, got {}",
        fx.file_count()
    );
    for name in names {
        assert!(fx.has_file_named(name), "missing {name}");
    }
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= names.len()),
        "each ingest should enqueue work"
    );
}

#[test]
fn rename_into_watch_dir_ingests() {
    let fx = Fixture::new("rename");
    let outside = fx.temp.path().join("staging");
    fs::create_dir_all(&outside).expect("staging");
    let src = outside.join("clip.mp4");
    fs::write(&src, b"rename-payload-bytes-0123456789").expect("write outside");

    let dest = fx.path("renamed-in.mp4");
    fs::rename(&src, &dest).expect("rename into watch");

    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("renamed-in.mp4")),
        "rename into watch dir should ingest"
    );
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "rename ingest should enqueue"
    );
}

#[test]
fn folder_moved_into_watch_dir_ingests_its_videos() {
    let fx = Fixture::new("folder");
    let outside = fx.temp.path().join("staging");
    fs::create_dir_all(outside.join("disc")).expect("staging");
    fs::write(outside.join("disc").join("one.mp4"), b"first").expect("write outside");
    fs::write(outside.join("two.mp4"), b"second one").expect("write outside");
    fs::rename(&outside, fx.path("Album")).expect("move folder into watch");
    assert!(
        wait_until(ingest_timeout, || fx.file_count() == 2),
        "got {} of 2",
        fx.file_count()
    );
}

#[test]
fn delete_does_not_ingest_or_crash() {
    let fx = Fixture::new("delete");
    let path = fx.path("soon-gone.mp4");
    fs::write(&path, b"delete-me-video-stub-bytes").expect("write");
    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("soon-gone.mp4")),
        "precondition ingest"
    );
    // Wait for enqueue to finish before snapshotting (DB row can land first)
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "precondition enqueue"
    );
    let count_before = fx.file_count();
    let jobs_before = fx.queued_job_count();

    fs::remove_file(&path).expect("delete");

    // Remove is ignored by design — no new rows / no panic; poll for quiescence
    let quiet_deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < quiet_deadline {
        assert!(fx.watcher.is_running(), "watcher must stay up after delete");
        assert_eq!(fx.file_count(), count_before, "delete must not add Files rows");
        assert_eq!(
            fx.queued_job_count(),
            jobs_before,
            "delete must not enqueue additional jobs"
        );
        thread::sleep(poll_interval);
    }
}

#[test]
fn queue_recovers_after_restart_following_watcher_enqueue() {
    let fx = Fixture::new("recover");
    let path = fx.path("recover-me.mp4");
    fs::write(&path, b"recover-enqueue-stub-payload").expect("write");
    assert!(
        wait_until(ingest_timeout, || fx.has_file_named("recover-me.mp4")),
        "ingest before recovery"
    );
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 1),
        "job enqueued by watcher"
    );

    let job_id = {
        let guard = fx.db.lock().expect("lock");
        let jobs = guard
            .list_jobs_with_status(&["queued"])
            .expect("queued jobs");
        assert!(!jobs.is_empty(), "expected persisted queued job");
        jobs[0].id
    };

    // Simulate crash mid-run then process restart via #34 recovery API
    fx.db
        .lock()
        .expect("lock")
        .update_job_state(job_id, "running", 1, None, true)
        .expect("mark running");

    fx.watcher.stop().expect("stop watcher before restart");

    let queue2 = TaskQueue::with_concurrency(1);
    let n = queue2
        .recover_and_resume_for_test(Arc::clone(&fx.db))
        .expect("recover+resume");
    assert!(n >= 1, "recovered jobs must execute, n={n}");

    // Drain may auto-retry; wait until the job is terminal (not queued/running)
    assert!(
        wait_until(ingest_timeout, || {
            let status = fx
                .db
                .lock()
                .expect("lock")
                .get_job(job_id)
                .expect("row")
                .status;
            status == "succeeded" || status == "failed"
        }),
        "after recovery job must end succeeded or failed"
    );
    let row = fx.db.lock().expect("lock").get_job(job_id).expect("row");
    assert!(
        row.status == "succeeded" || row.status == "failed",
        "unexpected terminal status {}",
        row.status
    );
}

fn job_status_after_drain(fx: &Fixture) -> String {
    let job_id = fx.db.lock().expect("lock").list_jobs_with_status(&["queued"]).expect("jobs")[0].id;
    fx.queue.drain_for_test().expect("drain");
    fx.db.lock().expect("lock").get_job(job_id).expect("row").status
}

#[test]
fn changing_the_watched_folders_keeps_queued_work() {
    let fx = Fixture::new("reload");
    fs::write(fx.path("waiting.mp4"), b"waiting-stub-payload").expect("write");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() >= 1));

    let added = fx.temp.path().join("added");
    fs::create_dir_all(&added).expect("mkdir");
    fx.watcher
        .start_for_test(
            vec![fx.watch_dir.clone(), added.clone()],
            Arc::clone(&fx.db),
            Arc::clone(&fx.queue),
            WatcherOptions::for_tests(),
        )
        .expect("reload");
    // What saving settings asks before it restarts anything
    assert!(fx.watcher.is_watching(&[fx.watch_dir.clone(), added]));
    assert!(!fx.watcher.is_watching(&[fx.watch_dir.clone()]));
    assert_ne!(job_status_after_drain(&fx), "cancelled");
}

#[test]
fn stopping_the_watcher_still_cancels_queued_work() {
    let fx = Fixture::new("stop_cancels");
    fs::write(fx.path("waiting.mp4"), b"waiting-stub-payload").expect("write");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() >= 1));
    fx.watcher.stop().expect("stop");
    assert_eq!(job_status_after_drain(&fx), "cancelled");
}

/// B1 + THE RULE: organized keeper K; drop exact + near copies with auto pipeline on.
/// New rows are deleted/flagged; K unchanged; queued pipelines soft-skip (succeeded, not Failed).
#[test]
fn auto_pipeline_exact_deleted_near_flagged_keeper_untouched() {
    let fx = Fixture::with_auto_pipeline("dedup_rule");
    let keeper_phash = "0000000000000000";
    let near_phash = "000000000000000f"; // hamming distance 4

    // Organized keeper outside the watch tree (not re-ingested)
    let lib = fx.temp.path().join("library");
    fs::create_dir_all(&lib).expect("lib");
    let keeper_path = lib.join("keeper.mp4");
    fs::write(&keeper_path, b"organized-keeper-bytes").expect("write k");
    let keeper_id = {
        let guard = fx.db.lock().expect("lock");
        let (id, _) = guard
            .upsert_file(
                keeper_path.to_str().expect("utf8"),
                22,
                Some(keeper_phash.into()),
            )
            .expect("insert k");
        guard.mark_file_organized(id).expect("organized_at");
        id
    };

    let exact_path = fx.path("exact-copy.mp4");
    let near_path = fx.path("near-copy.mp4");
    fs::write(&exact_path, b"exact-copy-stub-bytes!!").expect("exact");
    fs::write(
        PathBuf::from(format!("{}.phash", exact_path.display())),
        keeper_phash,
    )
    .expect("exact sidecar");
    fs::write(&near_path, b"near-copy-stub-bytes!!!").expect("near");
    fs::write(
        PathBuf::from(format!("{}.phash", near_path.display())),
        near_phash,
    )
    .expect("near sidecar");

    assert!(
        wait_until(ingest_timeout, || {
            fx.has_file_named("exact-copy.mp4") && fx.has_file_named("near-copy.mp4")
        }),
        "both copies should ingest before phash drain"
    );

    let (exact_id, near_id) = {
        let files = get_all_files(&fx.db).expect("list");
        let exact = files
            .iter()
            .find(|f| {
                Path::new(&f.file.path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    == Some("exact-copy.mp4")
            })
            .expect("exact row")
            .file
            .id;
        let near = files
            .iter()
            .find(|f| {
                Path::new(&f.file.path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    == Some("near-copy.mp4")
            })
            .expect("near row")
            .file
            .id;
        (exact, near)
    };
    assert_ne!(exact_id, keeper_id);
    assert_ne!(near_id, keeper_id);

    // Wait until watcher has enqueued phash+pipeline for both (4 jobs) or at least
    // one pipeline each — then drain so phash runs before pipeline (same-file serial).
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() >= 4),
        "expected phash+pipeline for each copy, got {}",
        fx.queued_job_count()
    );

    let finished = fx.queue.drain_for_test().expect("drain");
    assert!(finished >= 4, "drain finished {finished}");

    // Exact deleted; near flagged; keeper untouched
    assert!(
        fx.db.lock().expect("lock").get_file_by_id(exact_id).is_err(),
        "exact copy must be auto-deleted"
    );
    let near_row = fx
        .db
        .lock()
        .expect("lock")
        .get_file_by_id(near_id)
        .expect("near survives as suspected");
    assert_eq!(near_row.status, "suspected_duplicate");
    let keeper = fx
        .db
        .lock()
        .expect("lock")
        .get_file_by_id(keeper_id)
        .expect("keeper");
    assert_ne!(keeper.status, "suspected_duplicate");
    assert!(
        fx.db
            .lock()
            .expect("lock")
            .is_organized_file(keeper_id)
            .expect("org"),
        "keeper remains organized"
    );
    assert!(
        fx.db
            .lock()
            .expect("lock")
            .get_pending_suspected_duplicate(keeper_id)
            .expect("q")
            .is_none(),
        "keeper must never be auto-flagged"
    );

    // Pipeline jobs for both copies: succeeded soft-skip (not Failed / not retried)
    let jobs = fx
        .db
        .lock()
        .expect("lock")
        .list_jobs_with_status(&["succeeded", "failed", "queued", "running"])
        .expect("jobs");
    let pipeline_for = |fid: i64| {
        jobs.iter()
            .filter(|j| {
                j.job_type == "pipeline"
                    && j.payload.contains(&format!("\"file_id\":{fid}"))
            })
            .collect::<Vec<_>>()
    };
    let exact_pipes = pipeline_for(exact_id);
    let near_pipes = pipeline_for(near_id);
    assert!(
        !exact_pipes.is_empty(),
        "exact must have had a pipeline job enqueued"
    );
    assert!(
        !near_pipes.is_empty(),
        "near must have had a pipeline job enqueued"
    );
    for j in exact_pipes.iter().chain(near_pipes.iter()) {
        assert_eq!(
            j.status, "succeeded",
            "pipeline for file_id payload {} must soft-skip as succeeded, got {} err={:?}",
            j.payload, j.status, j.error
        );
        assert!(
            j.error.is_none() || j.error.as_deref() == Some(""),
            "soft-skip must not record a failure error: {:?}",
            j.error
        );
    }
}

#[test]
fn watching_starts_with_the_program_only_when_asked_to() {
    let fx = Fixture::closed("launch");
    let off = AppSettings {
        scan_directories: vec![fx.watch_dir.display().to_string()],
        ..AppSettings::default()
    };
    fx.launch(&off, WatcherOptions::for_tests());
    assert!(!fx.watcher.is_running());

    fx.open();
    assert!(fx.watcher.is_running());
    fx.add("new.mp4", first_phash);
    assert!(wait_until(ingest_timeout, || fx.has_file_named("new.mp4")));
}

#[test]
fn a_folder_that_is_gone_is_reported_and_the_others_are_watched() {
    let fx = Fixture::closed("gone");
    let gone = fx.temp.path().join("unplugged");
    let open = |folders: &[&Path]| {
        fx.open_with(folders, WatcherOptions::for_tests());
        fx.watcher.status()
    };

    for folders in [&[][..], &[gone.as_path()][..]] {
        let status = open(folders);
        assert!(!status.running);
        let problem = status.problem.expect("says why");
        assert_eq!(problem.contains("unplugged"), !folders.is_empty(), "{problem}");
    }

    let status = open(&[&gone, &fx.watch_dir]);
    assert!(status.running);
    assert_eq!(status.watched_paths, [fx.watch_dir.display().to_string()]);
    assert!(status.problem.expect("says why").contains("unplugged"));
    // So that saving the settings looks for the folder again
    assert!(!fx.watcher.is_watching(&[fx.watch_dir.clone()]));

    fx.watcher.stop().expect("stop");
    assert_eq!(fx.watcher.status().problem, None);
}

#[test]
fn a_video_added_while_closed_is_taken_exactly_once() {
    let fx = Fixture::watched_before("missed");
    fx.add("missed.mp4", "1111111111111111");
    fx.open();
    assert!(
        wait_until(ingest_timeout, || fx.queued_job_count() == 1),
        "taken like a new file"
    );
    assert!(fx.has_file_named("missed.mp4"));
    fx.close();

    fx.open_for_a_while();
    fx.open_for_a_while();
    assert_eq!(fx.all_jobs().len(), 2, "one for each video: {:?}", fx.all_jobs());
    assert_eq!(fx.file_count(), 2);
}

/// Its row leaves the library while the file stays, so the library alone cannot tell
#[test]
fn a_duplicate_added_while_closed_is_looked_at_once() {
    let fx = Fixture::watched_before("copy");
    fx.add("copy.mp4", first_phash);
    fx.open();
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 1));
    fx.close();
    assert!(!fx.has_file_named("copy.mp4") && fx.path("copy.mp4").exists());

    fx.open();
    thread::sleep(quiet_time);
    assert_eq!(fx.waiting(), 0, "nothing to ask about it either");
    assert_eq!(fx.all_jobs().len(), 2, "{:?}", fx.all_jobs());
}

#[test]
fn a_download_running_at_the_start_is_taken_when_it_is_done() {
    let fx = Fixture::watched_before("running");
    let begun = fx.path("begun.mp4");
    File::create(&begun).expect("a download that has no content yet");
    let running = fx.path("running.mp4");
    let writer = {
        let running = running.clone();
        thread::spawn(move || write_chunked(&running, 80, 128, Duration::from_millis(25)))
    };
    assert!(wait_until(ingest_timeout, || {
        running.metadata().is_ok_and(|m| m.len() > 0)
    }));

    fx.open();
    while !writer.is_finished() {
        assert!(!fx.has_file_named("running.mp4"), "taken before it was complete");
        thread::sleep(poll_interval);
    }
    writer.join().expect("writer");
    assert!(wait_until(ingest_timeout, || fx.has_file_named("running.mp4")));
    let files = get_all_files(&fx.db).expect("list");
    assert!(files.iter().any(|f| f.file.size == 80 * 128), "complete");

    assert!(!fx.has_file_named("begun.mp4"));
    fs::write(&begun, b"now it has").expect("write");
    assert!(wait_until(ingest_timeout, || fx.has_file_named("begun.mp4")));
}

#[test]
fn videos_from_before_the_first_look_wait_for_the_user() {
    let fx = Fixture::closed("old");
    fx.add("old-1.mp4", "1111111111111111");
    fx.add("old-2.mp4", "2222222222222222");
    fx.add("old-3.mp4", "4444444444444444");
    let mut options = WatcherOptions::for_tests();
    options.pipeline_override = Some(PipelineOptions::default());
    fx.open_with(&[&fx.watch_dir], options);
    assert!(wait_until(ingest_timeout, || fx.waiting() == 3));
    fx.add("new.mp4", "3333333333333333");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 2));
    thread::sleep(quiet_time);
    assert_eq!(fx.file_count(), 1, "only the new one");
    assert_eq!(fx.waiting(), 3);

    fs::remove_file(fx.path("old-3.mp4")).expect("the user deletes one");
    fx.watcher.answer_waiting(&fx.db, true).expect("yes");
    assert!(wait_until(ingest_timeout, || fx.queued_job_count() == 6));
    assert_eq!(fx.waiting(), 0);
    // Moving a batch is left to the preview, which can be undone
    let moves: Vec<bool> = fx
        .all_jobs()
        .iter()
        .filter(|job| job.job_type == "pipeline")
        .map(|job| job.payload.contains("\"enable_move\":true"))
        .collect();
    assert_eq!(moves, [true, false, false]);
}

#[test]
fn old_videos_keep_waiting_until_the_user_leaves_them_alone() {
    let fx = Fixture::closed("left_alone");
    fx.add("old.mp4", "1111111111111111");
    fx.open_for_a_while();
    fx.open();
    assert!(wait_until(ingest_timeout, || fx.waiting() == 1));
    fx.watcher.answer_waiting(&fx.db, false).expect("no");
    assert_eq!(fx.waiting(), 0);
    fx.close();

    fx.open_for_a_while();
    assert_eq!(fx.file_count(), 0);
    assert!(fx.watcher.answer_waiting(&fx.db, true).is_err(), "nobody would take them");
}

#[test]
fn taking_old_videos_in_can_be_called_off() {
    let fx = Fixture::closed("call_off");
    for i in 0..5 {
        fx.add(&format!("old-{i}.mp4"), &format!("{i}{i}{i}{i}{i}{i}{i}{i}11111111"));
    }
    fx.open();
    assert!(wait_until(ingest_timeout, || fx.waiting() == 5));
    fx.watcher.answer_waiting(&fx.db, true).expect("yes");
    assert!(wait_until(ingest_timeout, || fx.file_count() == 1));
    fx.watcher.answer_waiting(&fx.db, false).expect("no");
    assert_eq!(fx.waiting(), 0);
    // Enough for all of them, while only the next one was on its way
    thread::sleep(quiet_time * 2);
    assert!(fx.file_count() < 5, "{} taken", fx.file_count());
}

/// Downloaded again after it was moved away and removed from the library
#[test]
fn a_video_that_left_the_library_is_new_again() {
    let fx = Fixture::watched_before("again");
    let id = get_all_files(&fx.db).expect("list")[0].file.id;
    {
        let db = fx.db.lock().expect("lock");
        db.update_file_path(id, "/library/first.mp4").expect("organize");
        db.delete_file_record(id).expect("remove");
    }
    fx.open();
    assert!(wait_until(ingest_timeout, || fx.has_file_named("first.mp4")));
}

#[test]
fn many_new_videos_at_once_wait_for_the_user() {
    let fx = Fixture::watched_before("bulk");
    for i in 0..51 {
        fx.add(&format!("bulk-{i}.mp4"), "1111111111111111");
    }
    fx.open();
    assert!(wait_until(ingest_timeout, || fx.waiting() == 51));
    thread::sleep(quiet_time);
    assert_eq!(fx.file_count(), 1);
}
