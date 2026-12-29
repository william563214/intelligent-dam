//! Write-stability gate for Watcher ingest
//!
//! # Algorithm
//! 1. Poll file size and mtime every `poll_interval`
//! 2. Require `stable_checks` consecutive unchanged non-zero (size, mtime) samples
//! 3. Confirm the file is no longer held by a writer
//!    - **All platforms**: advisory exclusive lock (`fs4::FileExt::try_lock`)
//!      - Success: unlock and treat as free
//!      - WouldBlock: keep waiting
//!      - Other OS errors: fall back (size+mtime may be enough)
//!    - **Windows**: open with `share_mode(FILE_SHARE_READ)` so read-only
//!      holders (Explorer preview, players, seeders) do not block ingest,
//!      while a write handle that denies shared read still yields Held
//!    - **macOS**: `lsof -F a -- <path>` open-writer probe (same Held / Free /
//!      Unavailable semantics as the Windows share probe). Access modes `w`
//!      and `u` count as writers; read-only `r` does not. If `lsof` is
//!      missing, times out, or fails, warn once via `app_log` and degrade to
//!      size+mtime+flock so we never block all ingest
//!      (https://github.com/william563214/intelligent-dam/issues/68)
//!    - If size+mtime stay stable for `held_degrade_after` while the probe
//!      remains Held, degrade to stable with a warn (avoid 120s TimedOut /
//!      missed ingest). The caller is told, since the content may be incomplete:
//!      copy tools and downloaders often set the final size first, and NTFS keeps
//!      the mtime until the writer is done. Zero disables degrade. Shared by Windows share probe,
//!      macOS lsof probe, and advisory flock Held (#54)
//!
//! # Platform / filesystem notes
//! - **Unix (non-macOS)**: advisory `flock` (or equivalent). Downloaders that
//!   hold an exclusive lock delay ingest until they release it. Size+mtime
//!   still catches writers that never lock.
//! - **macOS**: same flock path, plus the `lsof` open-writer probe above so a
//!   downloader that pauses longer than the size/mtime window without holding
//!   an advisory lock is still treated as Held until the write handle closes
//!   (or `held_degrade_after` fires). Same-process flock on macOS is
//!   process-scoped: a second fd in the writer process can take the lock
//!   while the first still holds it, so e2e pause tests must use a
//!   cross-process writer (#93). The `lsof -F` parser is a pure function
//!   tested on all CI platforms even though the probe runs only on macOS.
//! - **Windows**: many copy tools do not take an advisory lock; size+mtime
//!   plus the FILE_SHARE_READ open probe are the primary signals.
//! - **mtime granularity**: FAT and some SMB mounts update mtime in 2s (or
//!   coarser) steps. Brief true growth can look mtime-stable; size still
//!   changes, and the writer share / lsof probe covers mid-copy pauses.
//! - **mtime unavailable**: if `metadata.modified()` fails, `mtime` is
//!   `None` and only size participates in equality (both sides `None`).
//! - **delete / rename mid-wait**: a missing path (or probe `Gone`) resets
//!   the stable streak and uses `missing_grace` before `Missing`.
//!
//! Optional container tail checks (e.g. ffprobe) are intentionally omitted:
//! they add process spawn cost and false negatives on partial-but-readable
//! media without a clear win over size+mtime+writer-probe.
//!
//! Timeouts never hang forever. Callers must not hold the DB mutex across
//! this wait. Failures do not write `scrape_failed` (that status is reserved
//! for scrape pipeline outcomes per the status machine).

use crate::app_log;
use fs4::{FileExt, TryLockError};
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use thiserror::Error;

/// ErrorLog category for stability gate config / held-degrade warns (#54)
#[allow(non_upper_case_globals)]
pub const stability_error_category: &str = "stability";

/// Process-wide cache for [`StabilityOptions::from_env`] (read + warn once)
#[allow(non_upper_case_globals)]
static env_options_bundle: OnceLock<(StabilityOptions, Vec<String>)> = OnceLock::new();

#[allow(non_upper_case_globals)]
const default_poll_interval: Duration = Duration::from_millis(500);

#[allow(non_upper_case_globals)]
const default_stable_checks: u32 = 3;

#[allow(non_upper_case_globals)]
const default_timeout: Duration = Duration::from_secs(120);

#[allow(non_upper_case_globals)]
const default_missing_grace: Duration = Duration::from_secs(5);

/// Size+mtime stable this long while probe stays Held → degrade (warn)
#[allow(non_upper_case_globals)]
const default_held_degrade_after: Duration = Duration::from_secs(30);

#[allow(non_upper_case_globals)]
const floor_poll_interval: Duration = Duration::from_millis(50);

#[allow(non_upper_case_globals)]
const floor_stable_checks: u32 = 2;

#[allow(non_upper_case_globals)]
const floor_timeout: Duration = Duration::from_secs(5);

#[allow(non_upper_case_globals)]
const env_poll_ms: &str = "IDAM_STABILITY_POLL_MS";

#[allow(non_upper_case_globals)]
const env_stable_checks: &str = "IDAM_STABILITY_CHECKS";

#[allow(non_upper_case_globals)]
const env_timeout_secs: &str = "IDAM_STABILITY_TIMEOUT_SECS";

#[allow(non_upper_case_globals)]
const env_missing_grace_ms: &str = "IDAM_STABILITY_MISSING_GRACE_MS";

#[allow(non_upper_case_globals)]
const env_held_degrade_ms: &str = "IDAM_STABILITY_HELD_DEGRADE_MS";

/// Tunables for [`wait_until_stable`].
#[derive(Debug, Clone)]
pub struct StabilityOptions {
    pub poll_interval: Duration,
    pub stable_checks: u32,
    pub timeout: Duration,
    /// How long to tolerate a path that does not exist yet (rename races)
    pub missing_grace: Duration,
    /// After size+mtime stay stable this long while the writer probe remains
    /// Held, accept the file with a warn. Zero disables degrade (wait until
    /// timeout / unlock).
    pub held_degrade_after: Duration,
}

impl Default for StabilityOptions {
    fn default() -> Self {
        Self {
            poll_interval: default_poll_interval,
            stable_checks: default_stable_checks,
            timeout: default_timeout,
            missing_grace: default_missing_grace,
            held_degrade_after: default_held_degrade_after,
        }
    }
}

impl StabilityOptions {
    /// Built-in defaults with optional env overrides for production tuning
    ///
    /// Cached in-process via [`OnceLock`]: env is read and config warns are
    /// emitted through [`app_log`] at most once per process (matches README)
    pub fn from_env() -> Self {
        env_options_bundle
            .get_or_init(|| {
                let (opts, warns) =
                    Self::from_lookup_collecting(|name| std::env::var(name).ok());
                for message in &warns {
                    app_log::warn(message);
                }
                (opts, warns)
            })
            .0
            .clone()
    }

    /// Warnings produced the first time [`from_env`] ran (empty if unused)
    pub fn env_startup_warnings() -> &'static [String] {
        env_options_bundle
            .get()
            .map(|(_, warns)| warns.as_slice())
            .unwrap_or(&[])
    }

    /// Same as [`from_env`] but reads via `get` (tests inject values; no `set_var`)
    ///
    /// Emits parse / clamp / ineffective-degrade warns via [`app_log`] each call
    /// (unlike [`from_env`], which dedupes for the process lifetime)
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let (opts, warns) = Self::from_lookup_collecting(get);
        for message in &warns {
            app_log::warn(message);
        }
        opts
    }

    /// Build options and return warn messages without emitting them
    pub fn from_lookup_collecting(get: impl Fn(&str) -> Option<String>) -> (Self, Vec<String>) {
        let mut opts = Self::default();
        let mut warns = Vec::new();

        if let Some(raw) = get(env_poll_ms) {
            match parse_u64_env(env_poll_ms, &raw) {
                Some(ms) => {
                    let clamped = ms.max(floor_poll_interval.as_millis() as u64);
                    if clamped != ms {
                        warns.push(format!(
                            "{env_poll_ms}={ms} clamped to {} ms (floor)",
                            floor_poll_interval.as_millis()
                        ));
                    }
                    opts.poll_interval = Duration::from_millis(clamped);
                }
                None => warns.push(format!("ignoring invalid {env_poll_ms}={raw:?} (expected u64)")),
            }
        }

        if let Some(raw) = get(env_stable_checks) {
            match parse_u64_env(env_stable_checks, &raw) {
                Some(n) => {
                    let capped = n.min(u64::from(u32::MAX));
                    let clamped = capped.max(u64::from(floor_stable_checks));
                    if clamped != n {
                        warns.push(format!(
                            "{env_stable_checks}={n} clamped to {clamped} (floor {floor_stable_checks})"
                        ));
                    }
                    opts.stable_checks = clamped as u32;
                }
                None => {
                    warns.push(format!(
                        "ignoring invalid {env_stable_checks}={raw:?} (expected u64)"
                    ));
                }
            }
        }

        if let Some(raw) = get(env_timeout_secs) {
            match parse_u64_env(env_timeout_secs, &raw) {
                Some(secs) => {
                    let floor_secs = floor_timeout.as_secs();
                    let clamped = secs.max(floor_secs);
                    if clamped != secs {
                        warns.push(format!(
                            "{env_timeout_secs}={secs} clamped to {clamped} s (floor)"
                        ));
                    }
                    opts.timeout = Duration::from_secs(clamped);
                }
                None => {
                    warns.push(format!(
                        "ignoring invalid {env_timeout_secs}={raw:?} (expected u64)"
                    ));
                }
            }
        }

        if let Some(raw) = get(env_missing_grace_ms) {
            match parse_u64_env(env_missing_grace_ms, &raw) {
                Some(ms) => {
                    opts.missing_grace = Duration::from_millis(ms.max(1));
                }
                None => {
                    warns.push(format!(
                        "ignoring invalid {env_missing_grace_ms}={raw:?} (expected u64)"
                    ));
                }
            }
        }

        if let Some(raw) = get(env_held_degrade_ms) {
            match parse_u64_env(env_held_degrade_ms, &raw) {
                Some(ms) => {
                    // 0 disables degrade; otherwise keep as requested
                    opts.held_degrade_after = Duration::from_millis(ms);
                }
                None => {
                    warns.push(format!(
                        "ignoring invalid {env_held_degrade_ms}={raw:?} (expected u64)"
                    ));
                }
            }
        }

        warns.extend(opts.ineffective_held_degrade_warnings());
        (opts, warns)
    }

    /// Warn text when held_degrade can never fire before timeout (#54)
    pub fn ineffective_held_degrade_warnings(&self) -> Vec<String> {
        if self.held_degrade_after.is_zero() {
            return Vec::new();
        }
        if self.held_degrade_after < self.timeout {
            return Vec::new();
        }
        vec![format!(
            "{env_held_degrade_ms}={:?} >= timeout {:?}: held degrade will never run (TimedOut wins); set held degrade below timeout or use 0 to disable",
            self.held_degrade_after, self.timeout
        )]
    }

    /// Faster timings for unit and integration tests
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests() -> Self {
        Self {
            poll_interval: Duration::from_millis(40),
            stable_checks: 3,
            timeout: Duration::from_millis(800),
            missing_grace: Duration::from_millis(200),
            // Long enough that unlock-delay tests are not short-circuited
            held_degrade_after: Duration::from_secs(5),
        }
    }

    /// Watcher e2e: 100ms x5 (~500ms unchanged) so chunked writes with ~25ms
    /// pauses cannot pass the gate mid-growth (clear margin vs growth cadence)
    #[cfg(feature = "test-support")]
    pub fn for_watcher_e2e() -> Self {
        Self {
            poll_interval: Duration::from_millis(100),
            stable_checks: 5,
            timeout: Duration::from_secs(15),
            missing_grace: Duration::from_secs(2),
            // Pause tests sleep ~1.8s; degrade must stay well above that
            held_degrade_after: Duration::from_secs(10),
        }
    }
}

fn parse_u64_env(_name: &str, raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

#[derive(Debug, Error)]
pub enum StabilityError {
    #[error("timed out waiting for file to become stable: {path}")]
    TimedOut { path: String },
    #[error("aborted while waiting for file stability: {path}")]
    Aborted { path: String },
    #[error("file disappeared while waiting for stability: {path}")]
    Missing { path: String },
    #[error("io error while checking stability of {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
}

/// Successful stability wait outcome (#54: surface held-degrade for ErrorLog)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StableOutcome {
    pub size: u64,
    /// True when size+mtime were stable but the writer probe stayed Held and
    /// we accepted after [`StabilityOptions::held_degrade_after`]
    pub held_degraded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileSample {
    pub(crate) size: u64,
    /// None when the filesystem does not expose mtime
    mtime: Option<SystemTime>,
}

/// Wait until `path` looks fully written then return its final size in bytes.
///
/// `should_abort` is polled each loop so Watcher stop can cancel waits.
pub fn wait_until_stable<F>(
    path: &Path,
    options: &StabilityOptions,
    should_abort: F,
) -> Result<StableOutcome, StabilityError>
where
    F: FnMut() -> bool,
{
    wait_until_stable_with(path, options, should_abort, try_confirm_ready)
}

fn wait_until_stable_with<F, P>(
    path: &Path,
    options: &StabilityOptions,
    mut should_abort: F,
    mut probe: P,
) -> Result<StableOutcome, StabilityError>
where
    F: FnMut() -> bool,
    P: FnMut(&Path) -> LockProbe,
{
    let path_label = path.display().to_string();
    let started = Instant::now();
    let mut last_sample: Option<FileSample> = None;
    let mut stable_count: u32 = 0;
    let mut first_seen_missing = true;
    let mut missing_since: Option<Instant> = None;
    let mut probe_held_since: Option<Instant> = None;

    let required = options.stable_checks.max(1);

    loop {
        if should_abort() {
            return Err(StabilityError::Aborted {
                path: path_label,
            });
        }

        if started.elapsed() > options.timeout {
            return Err(StabilityError::TimedOut {
                path: path_label,
            });
        }

        match sample_file(path) {
            Ok(None) => {
                if first_seen_missing {
                    missing_since = Some(Instant::now());
                    first_seen_missing = false;
                }
                if let Some(since) = missing_since {
                    if since.elapsed() > options.missing_grace {
                        return Err(StabilityError::Missing {
                            path: path_label,
                        });
                    }
                }
                last_sample = None;
                stable_count = 0;
                probe_held_since = None;
            }
            Ok(Some(sample)) => {
                first_seen_missing = true;
                missing_since = None;

                if sample.size == 0 {
                    last_sample = Some(sample);
                    stable_count = 0;
                    probe_held_since = None;
                } else if last_sample == Some(sample) {
                    stable_count = stable_count.saturating_add(1);
                } else {
                    last_sample = Some(sample);
                    stable_count = 1;
                    probe_held_since = None;
                }

                if stable_count >= required {
                    match probe(path) {
                        LockProbe::Free | LockProbe::Unavailable => {
                            // The probe takes time: a writer may have added more and
                            // left meanwhile. The next sample then starts over.
                            if matches!(sample_file(path), Ok(Some(now)) if now == sample) {
                                return Ok(StableOutcome {
                                    size: sample.size,
                                    held_degraded: false,
                                });
                            }
                        }
                        LockProbe::Held => {
                            let now = Instant::now();
                            let since = probe_held_since.get_or_insert(now);
                            if !options.held_degrade_after.is_zero()
                                && now.duration_since(*since) >= options.held_degrade_after
                            {
                                let message = format!(
                                    "stability: writer probe still Held after {:?} of size+mtime-stable for {}; degrading to stable",
                                    options.held_degrade_after, path_label
                                );
                                app_log::warn(&message);
                                return Ok(StableOutcome {
                                    size: sample.size,
                                    held_degraded: true,
                                });
                            }
                            // Keep near the threshold so the next matching sample re-probes
                            stable_count = required.saturating_sub(1);
                        }
                        LockProbe::Gone => {
                            // Vanished between sample and open; reuse missing_grace
                            if first_seen_missing {
                                missing_since = Some(Instant::now());
                                first_seen_missing = false;
                            }
                            if let Some(since) = missing_since {
                                if since.elapsed() > options.missing_grace {
                                    return Err(StabilityError::Missing {
                                        path: path_label,
                                    });
                                }
                            }
                            last_sample = None;
                            stable_count = 0;
                            probe_held_since = None;
                        }
                    }
                }
            }
            Err(source) => {
                return Err(StabilityError::Io {
                    path: path_label,
                    source,
                });
            }
        }

        thread::sleep(options.poll_interval);
    }
}

enum LockProbe {
    Free,
    Held,
    /// Path disappeared between metadata sample and open (rename/delete).
    /// Mapped like a missing sample so `missing_grace` still applies.
    Gone,
    /// OS / filesystem does not support the probe; size+mtime may be enough
    Unavailable,
}

pub(crate) fn sample_file(path: &Path) -> io::Result<Option<FileSample>> {
    match fs::metadata(path) {
        Ok(meta) => {
            if meta.is_file() {
                // modified() can fail on exotic FS; treat as size-only equality
                let mtime = meta.modified().ok();
                Ok(Some(FileSample {
                    size: meta.len(),
                    mtime,
                }))
            } else {
                Ok(None)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// True while a program still has the file open for writing, as far as the system tells
pub(crate) fn is_held(path: &Path) -> bool {
    matches!(try_confirm_ready(path), LockProbe::Held)
}

fn try_confirm_ready(path: &Path) -> LockProbe {
    // Platform writer probes first so we do not open another handle that would
    // itself interact with sharing / open-file checks.
    #[cfg(windows)]
    {
        match try_windows_share_read(path) {
            LockProbe::Held => return LockProbe::Held,
            LockProbe::Gone => return LockProbe::Gone,
            LockProbe::Free | LockProbe::Unavailable => {}
        }
    }

    #[cfg(target_os = "macos")]
    {
        match try_macos_lsof_writers(path) {
            LockProbe::Held => return LockProbe::Held,
            LockProbe::Gone => return LockProbe::Gone,
            LockProbe::Free | LockProbe::Unavailable => {}
        }
    }

    try_confirm_exclusive(path)
}

fn try_confirm_exclusive(path: &Path) -> LockProbe {
    let file = match File::open(path) {
        Ok(f) => f,
        // NotFound here is Gone (not Held): avoid treating delete as a held lock
        Err(e) if e.kind() == io::ErrorKind::NotFound => return LockProbe::Gone,
        Err(_) => return LockProbe::Unavailable,
    };

    // 明確走 fs4::FileExt 避免與 std::fs::File::try_lock (1.89+) 固有方法衝突
    match FileExt::try_lock(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            LockProbe::Free
        }
        Err(TryLockError::WouldBlock) => LockProbe::Held,
        Err(TryLockError::Error(_)) => LockProbe::Unavailable,
    }
}

/// Open for read while allowing other readers (`FILE_SHARE_READ`).
/// A write handle that does not share read yields sharing/lock violation → Held.
/// Read-only holders (preview, player, seeder) typically pass → Free.
#[cfg(windows)]
fn try_windows_share_read(path: &Path) -> LockProbe {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    // Win32: ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION (no windows-sys dep)
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    // FILE_SHARE_READ
    const FILE_SHARE_READ: u32 = 0x0000_0001;

    match OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    {
        Ok(_file) => LockProbe::Free,
        // Gone: delete/rename between sample and probe; missing_grace still applies
        Err(e) if e.kind() == io::ErrorKind::NotFound => LockProbe::Gone,
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => LockProbe::Held,
        Err(e) if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION) => LockProbe::Held,
        Err(_) => LockProbe::Unavailable,
    }
}

/// Cap for a single `lsof` probe so a hung helper cannot stall the gate (#68)
#[cfg(target_os = "macos")]
#[allow(non_upper_case_globals)]
const lsof_probe_timeout: Duration = Duration::from_millis(800);

#[cfg(target_os = "macos")]
#[allow(non_upper_case_globals)]
const lsof_probe_poll: Duration = Duration::from_millis(20);

/// Warn at most once per process when the macOS lsof probe cannot run
#[cfg(target_os = "macos")]
#[allow(non_upper_case_globals)]
static lsof_fallback_warned: OnceLock<()> = OnceLock::new();

#[cfg(target_os = "macos")]
fn warn_lsof_probe_fallback(reason: &str) {
    if lsof_fallback_warned.set(()).is_ok() {
        app_log::warn(&format!(
            "stability: macOS lsof writer probe unavailable ({reason}); falling back to size+mtime+flock (#68)"
        ));
    }
}

/// Parse `lsof -F` machine output for open write holders (#68).
///
/// Primary signal is access-mode fields (`a` lines from `lsof -F a`): modes
/// containing `w` (write) or `u` (read+write) count as a writer; `r` alone
/// does not. Also accepts a trailing `w`/`u` on `f` (FD) lines for defensive
/// compatibility with odd field layouts.
///
/// Pure and compiled under `cfg(test)` on every CI OS so Linux/Windows cover
/// the parser; production links it only on macOS for [`try_macos_lsof_writers`].
#[cfg(any(test, target_os = "macos"))]
fn lsof_f_output_indicates_write_holder(stdout: &str) -> bool {
    for line in stdout.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((tag, rest)) = line.split_at_checked(1) else {
            continue;
        };
        match tag {
            "a" => {
                if access_mode_is_write(rest) {
                    return true;
                }
            }
            "f" => {
                // Defensive: human FD forms like "3w" / "3u" if ever emitted in f
                if fd_field_indicates_write(rest) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(any(test, target_os = "macos"))]
fn access_mode_is_write(mode: &str) -> bool {
    mode.bytes().any(|b| b == b'w' || b == b'u')
}

#[cfg(any(test, target_os = "macos"))]
fn fd_field_indicates_write(fd: &str) -> bool {
    let bytes = fd.as_bytes();
    match bytes.last() {
        Some(b'w' | b'u') => {
            // Require a digit before the mode suffix (e.g. "3w"), or bare "w"/"u"
            bytes.len() == 1 || bytes.get(bytes.len() - 2).is_some_and(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// macOS open-writer probe via `lsof` (semantic peer of Windows share probe).
///
/// Held when another process has the path open for write / read-write.
/// Free when only readers (or nobody) hold it. Unavailable on tool failure
/// so callers fall through to flock + size/mtime without blocking ingest.
#[cfg(target_os = "macos")]
fn try_macos_lsof_writers(path: &Path) -> LockProbe {
    use std::io::Read;
    use std::process::{Command, Stdio};

    match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return LockProbe::Gone,
        Err(_) | Ok(_) => {}
    }

    let mut child = match Command::new("lsof")
        .args(["-F", "a", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            warn_lsof_probe_fallback(&format!("spawn failed: {e}"));
            return LockProbe::Unavailable;
        }
    };

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() >= lsof_probe_timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    warn_lsof_probe_fallback("timed out");
                    return LockProbe::Unavailable;
                }
                thread::sleep(lsof_probe_poll);
            }
            Err(e) => {
                let _ = child.kill();
                warn_lsof_probe_fallback(&format!("wait failed: {e}"));
                return LockProbe::Unavailable;
            }
        }
    }

    let mut stdout = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        if let Err(e) = out.read_to_end(&mut stdout) {
            warn_lsof_probe_fallback(&format!("stdout read failed: {e}"));
            return LockProbe::Unavailable;
        }
    }
    // Reap for exit status; lsof often exits 1 when no PIDs match (still Free)
    let _ = child.wait();

    let text = String::from_utf8_lossy(&stdout);
    if lsof_f_output_indicates_write_holder(&text) {
        LockProbe::Held
    } else {
        LockProbe::Free
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io::{Seek, SeekFrom, Write};
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn unique_temp_file(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = crate::test_dir().join(format!(
            "idam_stability_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("clip.mp4")
    }

    #[test]
    fn stable_file_returns_size() {
        let path = unique_temp_file("stable");
        fs::write(&path, b"hello-video-bytes").unwrap();

        let outcome = wait_until_stable(&path, &StabilityOptions::for_tests(), || false)
            .expect("stable file");
        assert_eq!(outcome.size, 17);
        assert!(!outcome.held_degraded);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn growing_file_waits_until_size_stops() {
        // Unlocked writer: wait must come from size growth, not lock Held.
        let path = unique_temp_file("growing");
        let path_for_writer = path.clone();
        let done = Arc::new(Mutex::new(false));
        let done_flag = Arc::clone(&done);

        let writer = thread::spawn(move || {
            let mut file = File::create(&path_for_writer).unwrap();
            for chunk in 0..8u8 {
                file.write_all(&[chunk; 64]).unwrap();
                // Persist before sleep so a crash mid-test does not leave a
                // partial buffer; size is already visible via metadata() after write
                file.sync_all().unwrap();
                // Grow faster than the stable window (4 * 40ms) so mid-write
                // samples cannot look stable under scheduler jitter.
                // Unlocked writer: this test relies on size growth alone
                // (macOS lsof would also see the open write handle as Held #68)
                thread::sleep(Duration::from_millis(15));
            }
            *done_flag.lock().unwrap() = true;
        });

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 4,
            timeout: Duration::from_secs(8),
            missing_grace: Duration::from_secs(1),
            held_degrade_after: Duration::from_secs(30),
        };

        let outcome = wait_until_stable(&path, &opts, || false).expect("eventually stable");
        writer.join().unwrap();
        assert!(*done.lock().unwrap());
        assert_eq!(outcome.size, 8 * 64);
        assert!(!outcome.held_degraded);
        assert_eq!(fs::metadata(&path).unwrap().len(), 8 * 64);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn file_that_changed_during_the_probe_is_not_stable_yet() {
        let path = unique_temp_file("probe_race");
        fs::write(&path, [0; 64]).unwrap();
        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(1),
            stable_checks: 2,
            timeout: Duration::from_secs(8),
            missing_grace: Duration::from_secs(1),
            held_degrade_after: Duration::ZERO,
        };
        let mut probes = 0;
        let outcome = wait_until_stable_with(&path, &opts, || false, |path| {
            probes += 1;
            if probes == 1 {
                // The writer finishes and closes the file while the probe runs
                fs::write(path, [0; 512]).unwrap();
            }
            LockProbe::Free
        })
        .expect("eventually stable");
        assert_eq!(outcome.size, 512);
        assert_eq!(probes, 2);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn growing_file_with_exclusive_lock_waits_until_unlock() {
        // Locked writer: gate must wait on Held, not declare mid-write size stable.
        let path = unique_temp_file("growing_locked");
        let path_for_writer = path.clone();
        let done = Arc::new(Mutex::new(false));
        let done_flag = Arc::clone(&done);

        let writer = thread::spawn(move || {
            let mut file = File::create(&path_for_writer).unwrap();
            FileExt::try_lock(&file).expect("writer holds exclusive lock while growing");
            for chunk in 0..8u8 {
                file.write_all(&[chunk; 64]).unwrap();
                file.sync_all().unwrap();
                thread::sleep(Duration::from_millis(15));
            }
            let _ = FileExt::unlock(&file);
            *done_flag.lock().unwrap() = true;
        });

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 4,
            timeout: Duration::from_secs(8),
            missing_grace: Duration::from_secs(1),
            held_degrade_after: Duration::from_secs(30),
        };

        let outcome = wait_until_stable(&path, &opts, || false).expect("eventually stable");
        writer.join().unwrap();
        assert!(*done.lock().unwrap());
        assert_eq!(outcome.size, 8 * 64);
        assert!(!outcome.held_degraded);
        assert_eq!(fs::metadata(&path).unwrap().len(), 8 * 64);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn size_change_resets_stability_even_when_mtime_fixed() {
        // Refs #68: isolate the size check — grow size each poll, keep mtime fixed.
        // Deterministic via should_abort (same pattern as mtime-churn test).
        let path = unique_temp_file("size_churn");
        fs::write(&path, b"x").unwrap();

        let path_for_cb = path.clone();
        let tick = Cell::new(0u64);
        let fixed_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(25),
            stable_checks: 3,
            timeout: Duration::from_millis(600),
            missing_grace: Duration::from_millis(100),
            held_degrade_after: Duration::from_secs(30),
        };

        let err = wait_until_stable(&path, &opts, || {
            let next = tick.get().saturating_add(1);
            tick.set(next);
            let mut file = File::options()
                .write(true)
                .open(&path_for_cb)
                .expect("open for size churn");
            file.seek(SeekFrom::End(0)).expect("seek end");
            file.write_all(b"x").expect("append byte");
            // Re-stamp the same mtime so only size can reset the stable streak
            file.set_modified(fixed_mtime).expect("set_modified fixed");
            file.sync_all().expect("sync after append");
            drop(file);
            let meta = fs::metadata(&path_for_cb).expect("meta");
            assert_eq!(
                meta.modified().ok(),
                Some(fixed_mtime),
                "mtime must stay fixed"
            );
            assert_eq!(meta.len(), 1 + next, "size must grow each poll");
            false
        })
        .expect_err("size churn");
        assert!(matches!(err, StabilityError::TimedOut { .. }));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn mtime_change_resets_stability_even_when_size_unchanged() {
        // Refs #68: gate must treat mtime churn (size fixed) as not-complete.
        // Deterministic: bump mtime inside should_abort (called every poll) so
        // each sample is guaranteed a new mtime — no second thread / scheduler race.
        let path = unique_temp_file("mtime");
        let payload = b"same-size-payload!!";
        fs::write(&path, payload).unwrap();

        let path_for_cb = path.clone();
        let tick = Cell::new(0u64);
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(25),
            stable_checks: 3,
            timeout: Duration::from_millis(600),
            missing_grace: Duration::from_millis(100),
            held_degrade_after: Duration::from_secs(30),
        };

        let err = wait_until_stable(&path, &opts, || {
            // Keep size fixed; rewrite without truncate then stamp a new mtime.
            // Do not use fs::write — it truncates to 0 first so the poll can see a
            // size change and the test would pass for the wrong reason.
            let next = tick.get().saturating_add(1);
            tick.set(next);
            let mut file = File::options()
                .write(true)
                .open(&path_for_cb)
                .expect("open for mtime bump");
            file.seek(SeekFrom::Start(0)).expect("seek start");
            file.write_all(payload).expect("rewrite payload");
            file.set_modified(base + Duration::from_secs(next))
                .expect("set_modified");
            file.sync_all().expect("sync after rewrite");
            drop(file);
            assert_eq!(
                fs::metadata(&path_for_cb).unwrap().len(),
                payload.len() as u64,
                "callback must not change size"
            );
            false
        })
        .expect_err("mtime churn");
        assert!(matches!(err, StabilityError::TimedOut { .. }));

        // After mtime settles the same bytes should pass
        let settle = StabilityOptions {
            poll_interval: Duration::from_millis(30),
            stable_checks: 3,
            timeout: Duration::from_secs(3),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_secs(30),
        };
        let outcome = wait_until_stable(&path, &settle, || false).expect("after settle");
        assert_eq!(outcome.size, payload.len() as u64);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn file_sample_equality_requires_matching_mtime() {
        let a = FileSample {
            size: 10,
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1)),
        };
        let b = FileSample {
            size: 10,
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(2)),
        };
        let c = FileSample {
            size: 10,
            mtime: a.mtime,
        };
        assert_ne!(a, b);
        assert_eq!(a, c);
        assert_ne!(
            a,
            FileSample {
                size: 11,
                mtime: a.mtime,
            }
        );
    }

    #[test]
    fn timeout_on_continuously_growing_file() {
        let path = unique_temp_file("timeout");
        let mut content = Vec::new();

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(30),
            stable_checks: 5,
            timeout: Duration::from_millis(350),
            missing_grace: Duration::from_millis(100),
            held_degrade_after: Duration::ZERO,
        };

        // Grow the file on every poll, so a stalled writer thread cannot look stable.
        // fs::write closes it again: only the growth may keep it from being ready
        let err = wait_until_stable(&path, &opts, || {
            content.extend([0; 32]);
            fs::write(&path, &content).unwrap();
            false
        })
        .expect_err("should time out");
        assert!(matches!(err, StabilityError::TimedOut { .. }));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn abort_flag_stops_wait() {
        let path = unique_temp_file("abort");
        fs::write(&path, b"x").unwrap();

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 50,
            timeout: Duration::from_secs(10),
            missing_grace: Duration::from_secs(1),
            held_degrade_after: Duration::from_secs(30),
        };

        let started = Instant::now();
        let err = wait_until_stable(&path, &opts, || started.elapsed() > Duration::from_millis(80))
            .expect_err("abort");
        assert!(matches!(err, StabilityError::Aborted { .. }));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn exclusive_lock_held_delays_until_unlock() {
        let path = unique_temp_file("lock");
        fs::write(&path, b"locked-content-bytes").unwrap();

        let holder = File::open(&path).unwrap();
        holder.try_lock().expect("take exclusive lock");

        let path_for_waiter = path.clone();
        let unlock_at = Instant::now() + Duration::from_millis(200);
        let unlocker = thread::spawn(move || {
            while Instant::now() < unlock_at {
                thread::sleep(Duration::from_millis(20));
            }
            let _ = holder.unlock();
            drop(holder);
        });

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 2,
            timeout: Duration::from_secs(3),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_secs(10),
        };

        let outcome =
            wait_until_stable(&path_for_waiter, &opts, || false).expect("after unlock");
        unlocker.join().unwrap();
        assert_eq!(outcome.size, 20);
        assert!(!outcome.held_degraded);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn held_degrade_accepts_after_threshold_while_probe_held() {
        let path = unique_temp_file("degrade");
        fs::write(&path, b"degrade-payload-bytes").unwrap();

        let holder = File::open(&path).unwrap();
        holder.try_lock().expect("hold lock for degrade test");

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(30),
            stable_checks: 2,
            timeout: Duration::from_secs(5),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_millis(250),
        };

        let outcome = wait_until_stable(&path, &opts, || false).expect("degrade to stable");
        assert_eq!(outcome.size, b"degrade-payload-bytes".len() as u64);
        assert!(outcome.held_degraded);
        drop(holder);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn held_with_degrade_disabled_times_out() {
        // #54: Held + IDAM_STABILITY_HELD_DEGRADE_MS=0 → TimedOut
        let path = unique_temp_file("held_no_degrade");
        fs::write(&path, b"held-no-degrade-bytes").unwrap();

        let holder = File::open(&path).unwrap();
        holder.try_lock().expect("hold lock");

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(30),
            stable_checks: 2,
            timeout: Duration::from_millis(350),
            missing_grace: Duration::from_millis(100),
            held_degrade_after: Duration::ZERO,
        };

        let err = wait_until_stable(&path, &opts, || false).expect_err("should time out");
        assert!(matches!(err, StabilityError::TimedOut { .. }));
        drop(holder);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_path_errors_after_grace() {
        let path = unique_temp_file("missing");
        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(20),
            stable_checks: 2,
            timeout: Duration::from_secs(2),
            missing_grace: Duration::from_millis(80),
            held_degrade_after: Duration::from_secs(30),
        };
        let err = wait_until_stable(&path, &opts, || false).expect_err("missing");
        assert!(matches!(err, StabilityError::Missing { .. }));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn from_lookup_none_keeps_defaults() {
        let opts = StabilityOptions::from_lookup(|_| None);
        assert_eq!(opts.poll_interval, default_poll_interval);
        assert_eq!(opts.stable_checks, default_stable_checks);
        assert_eq!(opts.timeout, default_timeout);
        assert_eq!(opts.missing_grace, default_missing_grace);
        assert_eq!(opts.held_degrade_after, default_held_degrade_after);
    }

    #[test]
    fn from_lookup_applies_floors() {
        let map: HashMap<&str, &str> = HashMap::from([
            (env_poll_ms, "1"),
            (env_stable_checks, "1"),
            (env_timeout_secs, "1"),
            (env_held_degrade_ms, "0"),
        ]);
        let opts = StabilityOptions::from_lookup(|k| map.get(k).map(|s| (*s).to_string()));
        assert_eq!(opts.poll_interval, floor_poll_interval);
        assert_eq!(opts.stable_checks, floor_stable_checks);
        assert_eq!(opts.timeout, floor_timeout);
        assert_eq!(opts.held_degrade_after, Duration::ZERO);
    }

    #[test]
    fn from_lookup_ignores_invalid_parse() {
        let map: HashMap<&str, &str> = HashMap::from([(env_poll_ms, "not-a-number")]);
        let (opts, warns) =
            StabilityOptions::from_lookup_collecting(|k| map.get(k).map(|s| (*s).to_string()));
        assert_eq!(opts.poll_interval, default_poll_interval);
        assert!(
            warns.iter().any(|w| w.contains(env_poll_ms) && w.contains("invalid")),
            "expected invalid-parse warn, got {warns:?}"
        );
    }

    #[test]
    fn from_lookup_warns_when_held_degrade_at_or_above_timeout() {
        let map: HashMap<&str, &str> = HashMap::from([
            (env_timeout_secs, "10"),
            (env_held_degrade_ms, "10000"),
        ]);
        let (opts, warns) =
            StabilityOptions::from_lookup_collecting(|k| map.get(k).map(|s| (*s).to_string()));
        assert_eq!(opts.timeout, Duration::from_secs(10));
        assert_eq!(opts.held_degrade_after, Duration::from_millis(10_000));
        assert!(
            warns.iter().any(|w| w.contains("never run")),
            "expected held_degrade>=timeout warn, got {warns:?}"
        );
        assert_eq!(opts.ineffective_held_degrade_warnings().len(), 1);
    }

    #[test]
    fn held_degrade_zero_does_not_warn_as_ineffective() {
        let map: HashMap<&str, &str> = HashMap::from([
            (env_timeout_secs, "10"),
            (env_held_degrade_ms, "0"),
        ]);
        let (opts, warns) =
            StabilityOptions::from_lookup_collecting(|k| map.get(k).map(|s| (*s).to_string()));
        assert_eq!(opts.held_degrade_after, Duration::ZERO);
        assert!(
            opts.ineffective_held_degrade_warnings().is_empty(),
            "0 disables degrade and must not warn"
        );
        assert!(
            warns.iter().all(|w| !w.contains("never run")),
            "unexpected ineffective-degrade warn: {warns:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_share_probe_write_held_then_free_read_free() {
        let path = unique_temp_file("win_share");
        let mut writer = File::create(&path).expect("create");
        writer.write_all(b"windows-share-probe").unwrap();
        writer.flush().unwrap();

        assert!(
            matches!(try_windows_share_read(&path), LockProbe::Held),
            "open write handle must yield Held"
        );

        drop(writer);
        assert!(
            matches!(try_windows_share_read(&path), LockProbe::Free),
            "after drop must be Free"
        );

        let reader = File::open(&path).expect("read-only open");
        assert!(
            matches!(try_windows_share_read(&path), LockProbe::Free),
            "read-only holder must still be Free (FILE_SHARE_READ)"
        );
        drop(reader);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_readonly_holder_still_reaches_stable() {
        let path = unique_temp_file("win_ro");
        fs::write(&path, b"readonly-holder-payload").unwrap();
        let reader = File::open(&path).expect("read-only");

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 2,
            timeout: Duration::from_secs(3),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_secs(10),
        };
        let outcome =
            wait_until_stable(&path, &opts, || false).expect("ingest despite reader");
        assert_eq!(outcome.size, b"readonly-holder-payload".len() as u64);
        assert!(!outcome.held_degraded);
        drop(reader);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    // --- lsof -F parser (#68): runs on all CI platforms ---------------------

    #[test]
    fn lsof_parse_empty_output_is_not_write_held() {
        assert!(!lsof_f_output_indicates_write_holder(""));
        assert!(!lsof_f_output_indicates_write_holder("\n\n"));
    }

    #[test]
    fn lsof_parse_readonly_access_is_not_write_held() {
        let out = "p1234\nf3\nar\ntREG\n";
        assert!(
            !lsof_f_output_indicates_write_holder(out),
            "read-only access must not count as writer"
        );
    }

    #[test]
    fn lsof_parse_write_access_is_write_held() {
        let out = "p1234\nf3\naw\ntREG\n";
        assert!(lsof_f_output_indicates_write_holder(out));
    }

    #[test]
    fn lsof_parse_readwrite_access_is_write_held() {
        let out = "p1234\nf4\nau\ntREG\n";
        assert!(
            lsof_f_output_indicates_write_holder(out),
            "read-write mode u must count as writer"
        );
    }

    #[test]
    fn lsof_parse_mixed_readers_and_writer_is_write_held() {
        let out = "\
p100\n\
f3\n\
ar\n\
tREG\n\
p200\n\
f5\n\
aw\n\
tREG\n\
p300\n\
f1\n\
ar\n\
";
        assert!(
            lsof_f_output_indicates_write_holder(out),
            "any write holder among readers must yield Held"
        );
    }

    #[test]
    fn lsof_parse_malformed_and_noise_lines_are_ignored() {
        assert!(!lsof_f_output_indicates_write_holder("not-field-output\nhello\n"));
        assert!(!lsof_f_output_indicates_write_holder("p1\ncchrome\nn/tmp/x\n"));
        // FD name fields without write suffix must not false-positive
        assert!(!lsof_f_output_indicates_write_holder("p1\nfcwd\ntDIR\n"));
        assert!(!lsof_f_output_indicates_write_holder("p1\nftxt\ntREG\n"));
    }

    #[test]
    fn lsof_parse_defensive_fd_mode_suffix() {
        assert!(lsof_f_output_indicates_write_holder("p1\nf3w\n"));
        assert!(lsof_f_output_indicates_write_holder("p1\nf3u\n"));
        assert!(!lsof_f_output_indicates_write_holder("p1\nf3r\n"));
    }

    #[test]
    fn held_degrade_path_matches_probe_held_semantics() {
        // #54 / #68: any LockProbe::Held source (flock, Windows share, macOS
        // lsof) must share the same degrade outcome after the threshold.
        let path = unique_temp_file("degrade_semantics");
        fs::write(&path, b"held-degrade-shared-path").unwrap();

        let holder = File::open(&path).unwrap();
        holder.try_lock().expect("simulate probe Held via flock");

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(25),
            stable_checks: 2,
            timeout: Duration::from_secs(4),
            missing_grace: Duration::from_millis(150),
            held_degrade_after: Duration::from_millis(200),
        };

        let started = Instant::now();
        let outcome = wait_until_stable(&path, &opts, || false).expect("degrade");
        assert!(outcome.held_degraded);
        assert_eq!(outcome.size, b"held-degrade-shared-path".len() as u64);
        assert!(
            started.elapsed() >= Duration::from_millis(180),
            "degrade must wait near held_degrade_after, not return immediately"
        );
        drop(holder);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_lsof_probe_write_held_then_free_read_free() {
        let path = unique_temp_file("mac_lsof");
        let mut writer = File::create(&path).expect("create");
        writer.write_all(b"macos-lsof-probe").unwrap();
        writer.flush().unwrap();

        assert!(
            matches!(try_macos_lsof_writers(&path), LockProbe::Held),
            "open write handle must yield Held via lsof"
        );

        drop(writer);
        assert!(
            matches!(try_macos_lsof_writers(&path), LockProbe::Free),
            "after drop must be Free"
        );

        let reader = File::open(&path).expect("read-only open");
        assert!(
            matches!(try_macos_lsof_writers(&path), LockProbe::Free),
            "read-only holder must still be Free"
        );
        drop(reader);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_open_writer_without_flock_blocks_until_release_or_degrades() {
        // #68: size+mtime stable mid-pause must not complete while write open
        let path = unique_temp_file("mac_writer_hold");
        let mut writer = File::create(&path).expect("create");
        writer.write_all(b"partial-macos-payload!!").unwrap();
        writer.flush().unwrap();

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 2,
            timeout: Duration::from_millis(500),
            missing_grace: Duration::from_millis(100),
            // Disable degrade so Held must surface as TimedOut
            held_degrade_after: Duration::ZERO,
        };

        let err = wait_until_stable(&path, &opts, || false).expect_err("held writer");
        assert!(matches!(err, StabilityError::TimedOut { .. }));

        drop(writer);
        let settle = StabilityOptions {
            poll_interval: Duration::from_millis(40),
            stable_checks: 2,
            timeout: Duration::from_secs(3),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_secs(10),
        };
        let outcome = wait_until_stable(&path, &settle, || false).expect("after release");
        assert_eq!(outcome.size, b"partial-macos-payload!!".len() as u64);
        assert!(!outcome.held_degraded);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_open_writer_held_degrade_accepts_like_windows() {
        // #54 + #68: lsof Held + held_degrade_after → held_degraded stable
        let path = unique_temp_file("mac_degrade");
        let mut writer = File::create(&path).expect("create");
        writer.write_all(b"macos-degrade-payload").unwrap();
        writer.flush().unwrap();

        let opts = StabilityOptions {
            poll_interval: Duration::from_millis(30),
            stable_checks: 2,
            timeout: Duration::from_secs(5),
            missing_grace: Duration::from_millis(200),
            held_degrade_after: Duration::from_millis(250),
        };

        let outcome = wait_until_stable(&path, &opts, || false).expect("degrade to stable");
        assert_eq!(outcome.size, b"macos-degrade-payload".len() as u64);
        assert!(outcome.held_degraded);
        drop(writer);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
