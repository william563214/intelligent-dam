//! SQLite database backup retention scheduling and safe restore (#111)

use crate::database::{current_schema_user_version, Database};
use crate::moving::{self, Work};
use crate::settings::{BackupSchedule, SettingsStore};
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Manager;

#[allow(non_upper_case_globals)]
const backup_filename_prefix: &str = "intelligent-dam-backup-";

#[allow(non_upper_case_globals)]
const backup_filename_suffix: &str = ".db";

#[allow(non_upper_case_globals)]
const pre_restore_marker: &str = "-pre-restore";

/// The only copies an older version of the program can still open
#[allow(non_upper_case_globals)]
const pre_upgrade_marker: &str = "-pre-upgrade";

#[allow(non_upper_case_globals)]
const default_backups_subdir: &str = "backups";

#[allow(non_upper_case_globals)]
const error_log_category_backup: &str = "backup";

#[allow(non_upper_case_globals)]
const error_log_category_restore: &str = "restore";

/// Skip on_startup auto backup when one ran within this window
#[allow(non_upper_case_globals)]
const startup_backup_min_interval: Duration = Duration::from_secs(6 * 60 * 60);

/// How often the background daily scheduler wakes
#[allow(non_upper_case_globals)]
const schedule_poll_interval: Duration = Duration::from_secs(60 * 60);

/// Serialize backup and restore so scheduler never races a restore
fn backup_ops_lock() -> &'static Mutex<()> {
    #[allow(non_upper_case_globals)]
    static backup_ops: OnceLock<Mutex<()>> = OnceLock::new();
    backup_ops.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackupFileInfo {
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    /// Modified time as UTC millis since epoch
    pub modified_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackupResult {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub deleted_old_count: usize,
}

/// Test-only fault injection after file replace before reopen (#111 blocker 2)
#[cfg(any(test, feature = "test-support"))]
pub mod restore_fault {
    use std::cell::Cell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static fail_reopen_flag: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_fail_reopen() {
        fail_reopen_flag.with(|f| f.set(true));
    }

    pub fn clear() {
        fail_reopen_flag.with(|f| f.set(false));
    }

    pub fn should_fail_reopen() -> bool {
        fail_reopen_flag.with(|f| {
            let armed = f.get();
            f.set(false);
            armed
        })
    }
}

#[cfg(not(any(test, feature = "test-support")))]
mod restore_fault {
    pub fn should_fail_reopen() -> bool {
        false
    }
}

/// Resolve the directory that stores backup files
pub fn resolve_backup_dir(app_data_dir: &Path, backup_dir_setting: &str) -> PathBuf {
    let trimmed = backup_dir_setting.trim();
    if trimmed.is_empty() {
        return app_data_dir.join(default_backups_subdir);
    }
    PathBuf::from(crate::path_template::normalize_db_path(trimmed))
}

/// Format `intelligent-dam-backup-YYYYMMDD-HHMMSS-mmm` in UTC
pub fn format_backup_timestamp(now: SystemTime) -> String {
    let (year, month, day, hour, min, sec, millis) = civil_utc_parts(now);
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}-{millis:03}")
}

fn civil_utc_parts(now: SystemTime) -> (i32, u32, u32, u32, u32, u32, u32) {
    let duration = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let millis_total = duration.as_millis();
    let millis = (millis_total % 1000) as u32;
    let secs = (millis_total / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let time_of_day = secs.rem_euclid(86_400) as u32;
    let hour = time_of_day / 3600;
    let min = (time_of_day % 3600) / 60;
    let sec = time_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, min, sec, millis)
}

/// Howard Hinnant civil_from_days (UTC calendar date from days since 1970-01-01)
fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u32, d as u32)
}

fn utc_day_number(ms: u64) -> i64 {
    (ms / 1000) as i64 / 86_400
}

fn system_time_to_ms(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn backup_name_stem(now: SystemTime, pre_restore: bool, suffix: Option<u32>) -> String {
    let stamp = format_backup_timestamp(now);
    let marker = if pre_restore { pre_restore_marker } else { "" };
    match suffix {
        None | Some(0) | Some(1) => {
            format!("{backup_filename_prefix}{stamp}{marker}{backup_filename_suffix}")
        }
        Some(n) => {
            format!("{backup_filename_prefix}{stamp}{marker}-{n}{backup_filename_suffix}")
        }
    }
}

fn tmp_companion(final_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.tmp", final_path.display()))
}

/// Reserve a unique final backup path with `create_new` and a companion `.tmp`
///
/// Returns `(final_path, tmp_path)`. Caller writes into `tmp_path` then renames.
pub fn allocate_backup_paths(
    dir: &Path,
    now: SystemTime,
    pre_restore: bool,
) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(dir).with_context(|| format!("create backup dir {}", dir.display()))?;

    let try_reserve = |name: String| -> Result<Option<(PathBuf, PathBuf)>> {
        let final_path = dir.join(&name);
        let tmp_path = tmp_companion(&final_path);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&final_path)
        {
            Ok(file) => {
                drop(file);
                // Clear any stale tmp beside a previous crash
                let _ = fs::remove_file(&tmp_path);
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp_path)
                {
                    Ok(tmp) => {
                        drop(tmp);
                        Ok(Some((final_path, tmp_path)))
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&final_path);
                        Err(anyhow!(
                            "reserve tmp backup {}: {e}",
                            tmp_path.display()
                        ))
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(anyhow!(
                "reserve backup {}: {e}",
                final_path.display()
            )),
        }
    };

    if let Some(paths) = try_reserve(backup_name_stem(now, pre_restore, None))? {
        return Ok(paths);
    }
    for suffix in 2u32..10_000 {
        if let Some(paths) = try_reserve(backup_name_stem(now, pre_restore, Some(suffix)))? {
            return Ok(paths);
        }
    }
    let nanos = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let marker = if pre_restore { pre_restore_marker } else { "" };
    try_reserve(format!(
        "{backup_filename_prefix}{}{marker}-{nanos}{backup_filename_suffix}",
        format_backup_timestamp(now)
    ))?
    .ok_or_else(|| anyhow!("unable to allocate unique backup filename"))
}

fn replace_file_atomically(tmp: &Path, final_path: &Path) -> Result<()> {
    // Windows cannot rename over an existing reserved final file
    if final_path.exists() {
        fs::remove_file(final_path).with_context(|| {
            format!("remove reserved backup {}", final_path.display())
        })?;
    }
    fs::rename(tmp, final_path).with_context(|| {
        format!(
            "rename backup tmp {} → {}",
            tmp.display(),
            final_path.display()
        )
    })?;
    Ok(())
}

pub fn is_backup_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(backup_filename_prefix) && lower.ends_with(backup_filename_suffix)
}

fn file_modified_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// List backup files newest first
pub fn list_backups(backup_dir: &Path) -> Result<Vec<BackupFileInfo>> {
    if !backup_dir.exists() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for entry in fs::read_dir(backup_dir)
        .with_context(|| format!("read backup dir {}", backup_dir.display()))?
    {
        let entry = entry.with_context(|| format!("read entry in {}", backup_dir.display()))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_backup_filename(name) {
            continue;
        }
        let meta = entry
            .metadata()
            .with_context(|| format!("stat {}", path.display()))?;
        rows.push(BackupFileInfo {
            file_name: name.to_string(),
            path: path.to_string_lossy().to_string(),
            size_bytes: meta.len(),
            modified_at_ms: file_modified_ms(&meta),
        });
    }
    rows.sort_by(|a, b| {
        b.modified_at_ms
            .cmp(&a.modified_at_ms)
            .then_with(|| b.file_name.cmp(&a.file_name))
    });
    Ok(rows)
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Delete oldest backups beyond `retention` (keeps newest N)
///
/// Paths in `exclude` are never deleted (protect restore source / pre-restore)
pub fn enforce_retention_excluding(
    backup_dir: &Path,
    retention: u32,
    exclude: &[&Path],
) -> Result<usize> {
    let keep = retention.max(1) as usize;
    let mut kept = 0usize;
    let mut deleted = 0usize;
    for old in list_backups(backup_dir)? {
        // Never auto-delete safety backups during aggressive cleanup
        if [pre_restore_marker, pre_upgrade_marker]
            .iter()
            .any(|marker| old.file_name.contains(marker))
        {
            continue;
        }
        // Empty files are backups that never got written
        if old.size_bytes > 0 && kept < keep {
            kept += 1;
            continue;
        }
        let old_path = PathBuf::from(&old.path);
        if exclude.iter().any(|p| same_path(p, &old_path)) {
            continue;
        }
        match fs::remove_file(&old.path) {
            Ok(()) => deleted += 1,
            Err(e) => {
                eprintln!("warn: failed to delete old backup {}: {e}", old.path);
            }
        }
    }
    Ok(deleted)
}

/// SQLite database files begin with this magic header
#[allow(non_upper_case_globals)]
const sqlite_header_magic: &[u8] = b"SQLite format 3\0";

fn looks_like_sqlite_file(path: &Path) -> Result<bool> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buf = [0u8; 16];
    let n = file
        .read(&mut buf)
        .with_context(|| format!("read header {}", path.display()))?;
    Ok(n >= sqlite_header_magic.len() && buf.starts_with(sqlite_header_magic))
}

/// Validate a candidate restore file without mutating the live DB
pub fn validate_backup_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("備份檔不存在: {}", path.display());
    }
    let meta = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    if meta.len() == 0 {
        bail!("備份檔是空檔: {}", path.display());
    }
    if !looks_like_sqlite_file(path)? {
        bail!(
            "備份檔不是合法 SQLite 資料庫（檔頭不符）: {}",
            path.display()
        );
    }

    // Read-only open is enough for header / user_version. FTS5 integrity_check
    // may need short-lived writes to validate the inverted index so run that on
    // a disposable temp copy and leave the real backup untouched (#76).
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| {
        anyhow!(
            "無法以 SQLite 開啟備份檔 {}: {e}（可能不是合法資料庫）",
            path.display()
        )
    })?;

    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| anyhow!("讀取 user_version 失敗 {}: {e}", path.display()))?;
    drop(conn);

    let max_version = current_schema_user_version();
    if user_version < 1 {
        bail!(
            "備份檔 schema 版本過低 (user_version={user_version}): {}",
            path.display()
        );
    }
    if user_version > max_version {
        bail!(
            "備份檔 schema 版本過新 (user_version={user_version} > {max_version}) 請先升級應用程式: {}",
            path.display()
        );
    }

    let parent = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let integrity_tmp = parent.join(format!(
        ".integrity-check-{}-{}.db",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("backup"),
        nanos
    ));
    if integrity_tmp.exists() {
        let _ = fs::remove_file(&integrity_tmp);
    }
    fs::copy(path, &integrity_tmp).with_context(|| {
        format!(
            "copy backup for integrity_check {} → {}",
            path.display(),
            integrity_tmp.display()
        )
    })?;

    let integrity_result = (|| -> Result<String> {
        let conn = Connection::open(&integrity_tmp).map_err(|e| {
            anyhow!(
                "無法開啟 integrity_check 暫存檔 {}: {e}",
                integrity_tmp.display()
            )
        })?;
        // integrity_check may return multiple rows when corrupted use first row
        let mut stmt = conn
            .prepare("PRAGMA integrity_check")
            .map_err(|e| anyhow!("integrity_check prepare {}: {e}", path.display()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| anyhow!("integrity_check query {}: {e}", path.display()))?;
        match rows.next() {
            Ok(Some(row)) => Ok(row.get::<_, String>(0).unwrap_or_default()),
            Ok(None) => Ok(String::new()),
            Err(e) => bail!(
                "備份檔完整性檢查失敗（無法讀取）: {} ({e})",
                path.display()
            ),
        }
    })();
    let _ = fs::remove_file(&integrity_tmp);
    let integrity = integrity_result?;
    if integrity != "ok" {
        bail!(
            "備份檔完整性檢查失敗 (integrity_check={integrity}): {}",
            path.display()
        );
    }
    Ok(())
}

fn log_on_conn(
    db: &Database,
    category: &str,
    path: Option<&str>,
    message: &str,
    detail: Option<&str>,
) {
    if let Err(e) = db.insert_error_log(category, None, path, message, detail) {
        eprintln!("db_backup: failed to write ErrorLog: {e}");
    }
}

fn log_db_message(
    db: &Arc<Mutex<Database>>,
    category: &str,
    path: Option<&str>,
    message: &str,
    detail: Option<&str>,
) {
    match db.try_lock() {
        Ok(guard) => log_on_conn(&guard, category, path, message, detail),
        Err(_) => {
            // Avoid deadlock if caller already holds the DB mutex
            eprintln!("db_backup: skip ErrorLog (db lock busy): {category}: {message}");
        }
    }
}

fn write_backup_to_tmp(
    db: &Arc<Mutex<Database>>,
    tmp: &Path,
) -> Result<()> {
    // Prefer secondary connection so the app Mutex is not held for the whole copy
    let src_path = {
        let guard = db
            .lock()
            .map_err(|e| anyhow!("Database lock error: {e}"))?;
        if guard.is_memory() {
            guard
                .online_backup_to(tmp)
                .with_context(|| format!("online backup to {}", tmp.display()))?;
            return Ok(());
        }
        guard.path().to_path_buf()
    };

    Database::online_backup_via_secondary(&src_path, tmp)
        .with_context(|| format!("online backup {} → {}", src_path.display(), tmp.display()))?;
    Ok(())
}

/// Copies the program was closed in the middle of. Another computer may be writing to the
/// same folder right now, so only old ones
fn remove_unfinished_copies(backup_dir: &Path, now: SystemTime) {
    for entry in fs::read_dir(backup_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let unfinished = name.to_str().is_some_and(|name| {
            let name = name.strip_suffix("-journal").unwrap_or(name);
            name.starts_with(backup_filename_prefix) && name.ends_with(".db.tmp")
        });
        let old = || {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            Some(now.duration_since(modified).ok()? > Duration::from_secs(24 * 60 * 60))
        };
        if unfinished && old() == Some(true) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn create_backup_unlocked(
    db: &Arc<Mutex<Database>>,
    backup_dir: &Path,
    retention: u32,
    pre_restore: bool,
    apply_retention: bool,
    retention_exclude: &[&Path],
) -> Result<BackupResult> {
    let (final_path, tmp_path) =
        allocate_backup_paths(backup_dir, SystemTime::now(), pre_restore)?;
    remove_unfinished_copies(backup_dir, SystemTime::now());

    let finish_err = |err: anyhow::Error| -> anyhow::Error {
        let _ = fs::remove_file(&tmp_path);
        let _ = fs::remove_file(&final_path);
        err
    };

    if let Err(e) = write_backup_to_tmp(db, &tmp_path) {
        return Err(finish_err(e));
    }

    if let Err(e) = replace_file_atomically(&tmp_path, &final_path) {
        return Err(finish_err(e));
    }
    let _ = fs::remove_file(&tmp_path);

    let size_bytes = match fs::metadata(&final_path) {
        Ok(meta) => meta.len(),
        Err(e) => {
            return Err(finish_err(anyhow!(
                "stat backup {}: {e}",
                final_path.display()
            )));
        }
    };

    let deleted_old_count = if apply_retention {
        let mut exclude = retention_exclude.to_vec();
        exclude.push(&final_path);
        enforce_retention_excluding(backup_dir, retention, &exclude).unwrap_or(0)
    } else {
        0
    };

    let dest_str = final_path.to_string_lossy().to_string();
    let file_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup.db")
        .to_string();

    log_db_message(
        db,
        error_log_category_backup,
        Some(&dest_str),
        if pre_restore {
            "pre-restore safety backup created"
        } else {
            "database backup created"
        },
        Some(&format!("size_bytes={size_bytes}; deleted_old={deleted_old_count}")),
    );

    Ok(BackupResult {
        path: dest_str,
        file_name,
        size_bytes,
        deleted_old_count,
    })
}

/// Create a backup of the live database using the online Backup API
pub fn create_backup(
    db: &Arc<Mutex<Database>>,
    backup_dir: &Path,
    retention: u32,
    pre_restore: bool,
) -> Result<BackupResult> {
    let _ops = backup_ops_lock()
        .lock()
        .map_err(|e| anyhow!("backup ops lock error: {e}"))?;
    // Manual / scheduled backups apply retention; pre-restore callers should
    // use create_backup_unlocked with apply_retention=false via restore path
    create_backup_unlocked(
        db,
        backup_dir,
        retention,
        pre_restore,
        !pre_restore,
        &[],
    )
}

/// Copies a library that opening it is about to upgrade; `None` when it is new or up to
/// date. Every step of an upgrade is saved on its own, so one that fails halfway leaves
/// a library the old version cannot open: this copy is the only way back.
pub fn backup_before_upgrade(
    db_path: &Path,
    app_data_dir: &Path,
    backup_dir_setting: &str,
) -> Result<Option<PathBuf>> {
    // Opening a missing file would create it
    if fs::metadata(db_path).map_or(true, |meta| meta.len() == 0) {
        return Ok(None);
    }
    let version: i32 = Connection::open(db_path)?
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= current_schema_user_version() {
        return Ok(None);
    }

    let stamp = format_backup_timestamp(SystemTime::now());
    let name = format!(
        "{backup_filename_prefix}{stamp}{pre_upgrade_marker}-v{version}{backup_filename_suffix}"
    );
    let copy_into = |dir: PathBuf| -> Result<PathBuf> {
        let copy = dir.join(&name);
        let tmp = tmp_companion(&copy);
        Database::online_backup_via_secondary(db_path, &tmp)
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(fs::rename(&tmp, &copy)?))
            .map_err(|e| {
                let _ = fs::remove_file(&tmp);
                e.context(format!("copy the library to {}", copy.display()))
            })?;
        Ok(copy)
    };
    // The chosen folder may be on a drive that is not connected right now
    copy_into(resolve_backup_dir(app_data_dir, backup_dir_setting))
        .or_else(|_| copy_into(resolve_backup_dir(app_data_dir, "")))
        .map(Some)
}

fn sidecar_paths(db_path: &Path) -> (PathBuf, PathBuf) {
    let wal = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm = PathBuf::from(format!("{}-shm", db_path.display()));
    (wal, shm)
}

fn remove_sidecars(db_path: &Path) {
    let (wal, shm) = sidecar_paths(db_path);
    let _ = fs::remove_file(&wal);
    let _ = fs::remove_file(&shm);
}

fn pre_replace_path(live_path: &Path) -> PathBuf {
    live_path.with_extension("db.pre-replace")
}

fn rollback_pre_replace(live_path: &Path, backup_of_live: &Path) -> Result<()> {
    if live_path.exists() {
        let _ = fs::remove_file(live_path);
    }
    remove_sidecars(live_path);
    if backup_of_live.exists() {
        fs::rename(backup_of_live, live_path).with_context(|| {
            format!(
                "rollback pre-replace {} → {}",
                backup_of_live.display(),
                live_path.display()
            )
        })?;
    }
    remove_sidecars(live_path);
    Ok(())
}

/// Restores since the program started; raised while the library is locked
#[allow(non_upper_case_globals)]
static restores: AtomicI64 = AtomicI64::new(0);

/// SQLite counts anew for a restored library, so its number alone may stay the same.
/// JavaScript reads the result exactly for the first two million restores.
pub fn data_version_across_restores(data_version: i64) -> i64 {
    data_version + (restores.load(Ordering::SeqCst) << 32)
}

pub fn restore_refused(busy: Work) -> anyhow::Error {
    match busy {
        Work::Organize => anyhow!(
            "正在整理或還原檔案，尚未還原備份。請等它完成；整理錯了可以用「還原上一批」復原"
        ),
        Work::File(_) | Work::TakeIn => {
            anyhow!("有檔案正在搬移或匯入，尚未還原備份。請等它完成後再試一次")
        }
        Work::Scan => anyhow!("正在掃描、產生封面或排入工作，尚未還原備份。請等它完成後再試一次"),
        Work::Restore => anyhow!("已經在還原備份，請等它完成"),
    }
}

/// Replace live DB file with `backup_path` after validation and a pre-restore backup
///
/// On Windows the live SQLite connection MUST be closed before rename/copy.
/// Close → replace → reopen holds the DB mutex the whole time.
#[cfg(any(test, feature = "test-support"))]
pub fn restore_from_backup(
    db: &Arc<Mutex<Database>>,
    backup_path: &Path,
    backup_dir: &Path,
    retention: u32,
) -> Result<BackupResult> {
    // Work in progress would go on in the restored library, with nothing to undo it
    let restoring = moving::try_claim(db, Work::Restore).map_err(restore_refused)?;
    restore_while_claimed(&restoring, db, backup_path, backup_dir, retention)
}

pub(crate) fn restore_while_claimed(
    _restoring: &moving::Claim,
    db: &Arc<Mutex<Database>>,
    backup_path: &Path,
    backup_dir: &Path,
    retention: u32,
) -> Result<BackupResult> {
    let _ops = backup_ops_lock()
        .lock()
        .map_err(|e| anyhow!("backup ops lock error: {e}"))?;

    fs::create_dir_all(backup_dir)
        .with_context(|| format!("create backup dir {}", backup_dir.display()))?;

    // Stage a private copy of the chosen source FIRST so retention / races
    // cannot delete the user-selected backup out from under us
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let source_staging = backup_dir.join(format!(".restore-source-staging-{nanos}.db"));
    if source_staging.exists() {
        let _ = fs::remove_file(&source_staging);
    }
    fs::copy(backup_path, &source_staging).inspect_err(|e| {
        log_db_message(
            db,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore aborted: failed to stage source backup",
            Some(&e.to_string()),
        );
    }).with_context(|| {
        format!(
            "copy restore source {} → {}",
            backup_path.display(),
            source_staging.display()
        )
    })?;

    let cleanup_source_staging = || {
        let _ = fs::remove_file(&source_staging);
    };

    if let Err(e) = validate_backup_file(&source_staging) {
        cleanup_source_staging();
        log_db_message(
            db,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore rejected: backup validation failed",
            Some(&e.to_string()),
        );
        return Err(e);
    }

    // Safety backup of current DB — do NOT run retention (Blocker 1)
    let pre = match create_backup_unlocked(
        db,
        backup_dir,
        retention,
        true,
        false,
        &[backup_path, source_staging.as_path()],
    ) {
        Ok(pre) => pre,
        Err(e) => {
            cleanup_source_staging();
            log_db_message(
                db,
                error_log_category_restore,
                None,
                "restore aborted: failed to create pre-restore backup",
                Some(&e.to_string()),
            );
            return Err(e);
        }
    };

    // Hold DB mutex for close → replace → reopen (Blocker 2)
    let mut guard = db
        .lock()
        .map_err(|e| anyhow!("Database lock error: {e}"))?;

    if guard.is_memory() {
        cleanup_source_staging();
        bail!("無法對 in-memory 資料庫執行還原");
    }
    let live_path = guard.path().to_path_buf();
    let live_path_str = live_path
        .to_str()
        .ok_or_else(|| anyhow!("db path is not utf-8"))?
        .to_string();

    let staged = live_path.with_extension("db.restore-staging");
    if staged.exists() {
        let _ = fs::remove_file(&staged);
    }
    if let Err(e) = fs::copy(&source_staging, &staged) {
        cleanup_source_staging();
        log_on_conn(
            &guard,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore aborted: failed to stage replacement beside live db",
            Some(&e.to_string()),
        );
        return Err(anyhow!(
            "copy staged source → {}: {e}",
            staged.display()
        ));
    }
    cleanup_source_staging();

    // Close live connection while still holding the mutex
    let placeholder = Database::new(":memory:").context("open placeholder db")?;
    let old = std::mem::replace(&mut *guard, placeholder);
    if let Err(e) = old.close() {
        match Database::new(&live_path_str) {
            Ok(reopened) => *guard = reopened,
            Err(reopen_err) => {
                eprintln!(
                    "error: failed to close DB ({e}) and reopen ({}): {reopen_err}",
                    live_path.display()
                );
            }
        }
        let _ = fs::remove_file(&staged);
        bail!("關閉資料庫連線失敗無法替換檔案: {e}");
    }

    let backup_of_live = pre_replace_path(&live_path);
    if backup_of_live.exists() {
        let _ = fs::remove_file(&backup_of_live);
    }

    let replace_result = (|| -> Result<()> {
        if live_path.exists() {
            fs::rename(&live_path, &backup_of_live).with_context(|| {
                format!(
                    "rename live {} → {}",
                    live_path.display(),
                    backup_of_live.display()
                )
            })?;
        }
        remove_sidecars(&live_path);

        match fs::rename(&staged, &live_path) {
            Ok(()) => Ok(()),
            Err(rename_err) => match fs::copy(&staged, &live_path) {
                Ok(_) => {
                    let _ = fs::remove_file(&staged);
                    Ok(())
                }
                Err(copy_err) => {
                    // Put original live file back before reopen attempt
                    let _ = rollback_pre_replace(&live_path, &backup_of_live);
                    Err(anyhow!(
                        "替換資料庫失敗 (rename: {rename_err}; copy: {copy_err})"
                    ))
                }
            },
        }
    })();

    if let Err(e) = replace_result {
        remove_sidecars(&live_path);
        let _ = fs::remove_file(&staged);
        match Database::new(&live_path_str) {
            Ok(reopened) => *guard = reopened,
            Err(reopen_err) => {
                eprintln!(
                    "error: restore replace failed ({e:#}) and reopen failed: {reopen_err}"
                );
            }
        }
        log_on_conn(
            &guard,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore failed during file replace",
            Some(&format!("{e:#}")),
        );
        return Err(e);
    }

    remove_sidecars(&live_path);

    // Reopen under the same lock; only then discard .pre-replace
    let reopen_result = if restore_fault::should_fail_reopen() {
        Err(anyhow!("injected restore reopen failure"))
    } else {
        Database::new(&live_path_str)
            .map_err(|e| anyhow!("reopen database after restore {}: {e}", live_path.display()))
    };

    match reopen_result {
        Ok(reopened) => {
            *guard = reopened;
            restores.fetch_add(1, Ordering::SeqCst);
            let _ = fs::remove_file(&backup_of_live);
            let _ = fs::remove_file(&staged);
            // Retention after successful restore may run but must keep source + pre-restore
            let pre_path = PathBuf::from(&pre.path);
            let _ = enforce_retention_excluding(
                backup_dir,
                retention,
                &[backup_path, pre_path.as_path()],
            );
            log_on_conn(
                &guard,
                error_log_category_restore,
                Some(&backup_path.to_string_lossy()),
                "database restored from backup",
                Some(&format!(
                    "pre_restore_backup={}; live={}",
                    pre.path,
                    live_path.display()
                )),
            );
            Ok(pre)
        }
        Err(e) => {
            // Roll original DB back from .pre-replace then reopen it
            if let Err(rb) = rollback_pre_replace(&live_path, &backup_of_live) {
                eprintln!("error: restore reopen failed and rollback failed: {rb:#}");
            }
            let _ = fs::remove_file(&staged);
            match Database::new(&live_path_str) {
                Ok(reopened) => {
                    *guard = reopened;
                    log_on_conn(
                        &guard,
                        error_log_category_restore,
                        Some(&backup_path.to_string_lossy()),
                        "restore failed on reopen; rolled back to previous database",
                        Some(&format!("{e:#}")),
                    );
                }
                Err(reopen_err) => {
                    eprintln!(
                        "error: restore reopen failed ({e:#}) and original reopen failed: {reopen_err}"
                    );
                }
            }
            Err(e)
        }
    }
}

/// Whether an automatic backup should run now for the given schedule
pub fn should_run_auto_backup(
    schedule: BackupSchedule,
    last_auto_backup_at_ms: Option<u64>,
    now: SystemTime,
    trigger: AutoBackupTrigger,
) -> bool {
    match schedule {
        BackupSchedule::Off => false,
        BackupSchedule::OnStartup => {
            if trigger != AutoBackupTrigger::Startup {
                return false;
            }
            let now_ms = system_time_to_ms(now);
            !matches!(
                last_auto_backup_at_ms,
                Some(prev)
                    if now_ms.saturating_sub(prev)
                        < startup_backup_min_interval.as_millis() as u64
            )
        }
        BackupSchedule::Daily => {
            let now_ms = system_time_to_ms(now);
            !matches!(
                last_auto_backup_at_ms,
                Some(prev) if utc_day_number(prev) == utc_day_number(now_ms)
            )
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoBackupTrigger {
    Startup,
    Scheduler,
}

/// Run scheduled backup when due and persist `last_auto_backup_at_ms`
pub fn maybe_run_auto_backup(
    db: &Arc<Mutex<Database>>,
    settings_store: &Mutex<SettingsStore>,
    trigger: AutoBackupTrigger,
) -> Result<Option<BackupResult>> {
    let (schedule, last_ms, backup_dir_setting, retention, app_data_dir) = {
        let store = settings_store
            .lock()
            .map_err(|e| anyhow!("Settings lock error: {e}"))?;
        // Told where it matters; it is no backup that failed, and maybe none is wanted
        let Ok(settings) = store.load() else {
            return Ok(None);
        };
        (
            settings.backup_schedule,
            settings.last_auto_backup_at_ms,
            settings.backup_dir.clone(),
            settings.backup_retention_count,
            store.app_data_dir().to_path_buf(),
        )
    };

    let now = SystemTime::now();
    if !should_run_auto_backup(schedule, last_ms, now, trigger) {
        return Ok(None);
    }

    let backup_dir = resolve_backup_dir(&app_data_dir, &backup_dir_setting);
    let result = create_backup(db, &backup_dir, retention, false)?;

    {
        let store = settings_store
            .lock()
            .map_err(|e| anyhow!("Settings lock error: {e}"))?;
        let mut settings = store.load()?;
        settings.last_auto_backup_at_ms = Some(system_time_to_ms(now));
        store
            .save(&settings)
            .with_context(|| "persist last_auto_backup_at_ms")?;
    }

    Ok(Some(result))
}

/// Makes the backup due at launch, then polls for daily ones. Both can take long on a
/// network drive, so not on the window's thread
pub fn spawn_backup_scheduler(db: Arc<Mutex<Database>>, app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("idam-db-backup".into())
        .spawn(move || {
            let mut due = (AutoBackupTrigger::Startup, "startup");
            loop {
                let (trigger, label) = due;
                // The app's own store: its lock keeps a save by the user from being undone
                let settings_store = app.state::<Mutex<SettingsStore>>();
                match maybe_run_auto_backup(&db, &settings_store, trigger) {
                    Ok(Some(result)) => {
                        eprintln!("info: {label} database backup created at {}", result.path);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let message = format!("{label} database backup failed");
                        eprintln!("warn: {message}: {e:#}");
                        // This thread holds no lock, so it can wait for its turn to write
                        if let Ok(guard) = db.lock() {
                            let detail = format!("{e:#}");
                            log_on_conn(
                                &guard,
                                error_log_category_backup,
                                None,
                                &message,
                                Some(&detail),
                            );
                        }
                    }
                }
                due = (AutoBackupTrigger::Scheduler, "scheduled");
                std::thread::sleep(schedule_poll_interval);
            }
        })
        .expect("spawn db backup scheduler");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[allow(non_upper_case_globals)]
    static test_counter: AtomicU64 = AtomicU64::new(0);

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let n = test_counter.fetch_add(1, Ordering::Relaxed);
        let dir = crate::test_dir().join(format!(
            "db_backup_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn seed_db(path: &Path) -> Arc<Mutex<Database>> {
        let db = Database::new(path.to_str().expect("utf8")).expect("open db");
        {
            db.insert_file("/videos/a.mp4", 1234, Some("deadbeef".to_string()))
                .expect("insert");
        }
        Arc::new(Mutex::new(db))
    }

    #[test]
    fn backup_filename_contains_millis_and_avoids_collision() {
        let dir = unique_dir("name");
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let (a, a_tmp) = allocate_backup_paths(&dir, now, false).expect("alloc a");
        let _ = fs::remove_file(&a_tmp);
        let name = a.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(backup_filename_prefix), "{name}");
        assert!(name.ends_with(".db"), "{name}");
        assert!(name.contains("-123"), "millis in name: {name}");
        // final already reserved via create_new
        let (b, b_tmp) = allocate_backup_paths(&dir, now, false).expect("alloc b");
        let _ = fs::remove_file(&b_tmp);
        assert_ne!(a, b);
        assert!(b
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("-123-2"));
    }

    #[test]
    fn backup_file_is_openable_and_retains_rows() {
        let dir = unique_dir("roundtrip");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let result = create_backup(&db, &backup_dir, 10, false).expect("backup");
        assert!(Path::new(&result.path).is_file());
        assert!(result.file_name.contains(backup_filename_prefix));
        // No leftover tmp
        assert!(
            !PathBuf::from(format!("{}.tmp", result.path)).exists(),
            "tmp must be cleaned"
        );

        let restored = Database::new(&result.path).expect("open backup");
        let file = restored
            .get_file_by_path("/videos/a.mp4")
            .expect("query")
            .expect("row");
        assert_eq!(file.size, 1234);
        assert_eq!(file.phash.as_deref(), Some("deadbeef"));
    }

    #[test]
    fn retention_deletes_oldest_backups() {
        let dir = unique_dir("retention");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        for _ in 0..4 {
            create_backup(&db, &backup_dir, 100, false).expect("backup");
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = list_backups(&backup_dir).expect("list");
        assert!(before.len() >= 4);
        let deleted = enforce_retention_excluding(&backup_dir, 2, &[]).expect("retain");
        assert!(deleted >= 2);
        let after = list_backups(&backup_dir).expect("list2");
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].file_name, before[0].file_name);
        assert_eq!(after[1].file_name, before[1].file_name);
    }

    #[test]
    fn retention_counts_only_usable_regular_backups() {
        let dir = unique_dir("retention_mixed");
        let backup_dir = dir.join("backups");
        let db = seed_db(&dir.join("live.db"));
        let make = |pre_restore| {
            std::thread::sleep(Duration::from_millis(5));
            create_backup(&db, &backup_dir, 100, pre_restore).expect("backup")
        };
        let oldest = make(false);
        let regular = [make(false), make(false)];
        let safety = [make(true), make(true)];
        // What a crash between claiming the name and writing the copy leaves
        let empty = PathBuf::from(&make(false).path);
        fs::write(&empty, b"").unwrap();

        assert_eq!(enforce_retention_excluding(&backup_dir, 2, &[]).expect("retain"), 2);
        assert!(!Path::new(&oldest.path).exists());
        assert!(!empty.exists());
        for kept in regular.iter().chain(&safety) {
            assert!(Path::new(&kept.path).is_file(), "{} must stay", kept.path);
        }
    }

    fn read_version(path: &Path) -> i32 {
        let conn = Connection::open(path).expect("open");
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version")
    }

    /// A library the previous version left behind, still open so that part of it is
    /// only in the `-wal` file, as after a crash
    fn older_library(path: &Path) -> Arc<Mutex<Database>> {
        let db = seed_db(path);
        let previous = current_schema_user_version() - 1;
        db.lock()
            .unwrap()
            .conn
            .execute_batch(&format!("PRAGMA user_version = {previous}"))
            .unwrap();
        db
    }

    #[test]
    fn an_older_library_is_copied_once_before_its_upgrade() {
        let dir = unique_dir("upgrade");
        let live = dir.join("live.db");
        let backups = dir.join("backups");
        let _last_run = older_library(&live);

        let copy = backup_before_upgrade(&live, &dir, "")
            .expect("backup")
            .expect("an older library needs a copy");
        let upgraded = Arc::new(Mutex::new(Database::new(live.to_str().unwrap()).unwrap()));

        assert_eq!(read_version(&live), current_schema_user_version());
        assert_eq!(read_version(&copy), current_schema_user_version() - 1);
        validate_backup_file(&copy).expect("complete");
        let size: i64 = Connection::open(&copy)
            .unwrap()
            .query_row("SELECT size FROM Files", [], |row| row.get(0))
            .expect("the library's one video");
        assert_eq!(size, 1234);

        // The next start has nothing to upgrade
        assert_eq!(backup_before_upgrade(&live, &dir, "").unwrap(), None);

        // Regular backups never push it out
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(5));
            create_backup(&upgraded, &backups, 1, false).expect("backup");
        }
        assert!(copy.is_file());
        assert_eq!(list_backups(&backups).unwrap().len(), 2);
    }

    #[test]
    fn a_new_library_gets_no_upgrade_copy() {
        let dir = unique_dir("no_upgrade");
        let live = dir.join("live.db");
        assert_eq!(backup_before_upgrade(&live, &dir, "").unwrap(), None);
        assert!(!live.exists(), "looking must not create it");
        // What a crash right after creating the file leaves
        fs::write(&live, b"").unwrap();
        assert_eq!(backup_before_upgrade(&live, &dir, "").unwrap(), None);
        assert!(!dir.join("backups").exists());
    }

    /// A chosen folder on a drive that is not connected must not cost the only way back
    #[test]
    fn the_upgrade_copy_uses_the_program_folder_when_the_chosen_one_is_gone() {
        let dir = unique_dir("upgrade_unplugged");
        let live = dir.join("live.db");
        let _last_run = older_library(&live);
        fs::write(dir.join("drive"), b"not a folder").unwrap();
        let chosen = dir.join("drive").join("backups");
        let copy = backup_before_upgrade(&live, &dir, chosen.to_str().unwrap())
            .expect("backup")
            .expect("copy");
        assert_eq!(copy.parent(), Some(dir.join("backups").as_path()));

        // Neither can be written: say so, and leave nothing half-written behind
        fs::remove_dir_all(dir.join("backups")).unwrap();
        fs::write(dir.join("backups"), b"not a folder either").unwrap();
        assert!(backup_before_upgrade(&live, &dir, chosen.to_str().unwrap()).is_err());
        assert_eq!(read_version(&live), current_schema_user_version() - 1);
    }

    #[test]
    fn backup_finishes_while_the_library_keeps_changing() {
        let dir = unique_dir("busy_backup");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);
        let writer = Connection::open(&db_path).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE Pad(b BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
                 INSERT INTO Pad SELECT zeroblob(4000) FROM n;",
            )
            .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writing = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    writer
                        .execute("UPDATE Pad SET b = randomblob(4000) WHERE rowid = 1", [])
                        .unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let (done, finished) = std::sync::mpsc::channel();
        let backing_up = std::thread::spawn(move || {
            let _ = done.send(create_backup(&db, &backup_dir, 10, false));
        });
        // Long enough for a slow disk; a backup that starts over never gets there
        let result = finished.recv_timeout(Duration::from_secs(60));
        stop.store(true, Ordering::Relaxed);
        writing.join().unwrap();
        backing_up.join().unwrap();
        let backup = result.expect("backup kept starting over").expect("backup");
        validate_backup_file(Path::new(&backup.path)).expect("usable copy");
    }

    #[test]
    fn unreadable_settings_are_no_failed_backup_and_not_replaced() {
        let dir = unique_dir("unreadable_settings");
        let db = seed_db(&dir.join("live.db"));
        let settings_path = dir.join("settings.json");
        fs::write(&settings_path, [0xff, 0xfe]).unwrap();
        let store = Mutex::new(SettingsStore::new(&dir));
        for trigger in [AutoBackupTrigger::Startup, AutoBackupTrigger::Scheduler] {
            assert!(maybe_run_auto_backup(&db, &store, trigger).unwrap().is_none());
        }
        assert_eq!(fs::read(&settings_path).unwrap(), [0xff, 0xfe]);
    }

    #[test]
    fn restore_replaces_data_and_writes_pre_restore_backup() {
        let dir = unique_dir("restore");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let snapshot = create_backup(&db, &backup_dir, 10, false).expect("snapshot");

        {
            let guard = db.lock().unwrap();
            guard
                .insert_file("/videos/b.mp4", 99, None)
                .expect("insert b");
        }

        let pre = restore_from_backup(&db, Path::new(&snapshot.path), &backup_dir, 10)
            .expect("restore");
        assert!(pre.file_name.contains(pre_restore_marker));
        assert!(Path::new(&pre.path).is_file());

        let guard = db.lock().unwrap();
        assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
        assert!(
            guard.get_file_by_path("/videos/b.mp4").unwrap().is_none(),
            "post-snapshot row must disappear after restore"
        );
        drop(guard);

        // The library page looks at this number only
        let version = || data_version_across_restores(db.lock().unwrap().data_version().unwrap());
        for _ in 0..3 {
            let before = version();
            restore_from_backup(&db, Path::new(&snapshot.path), &backup_dir, 10).unwrap();
            assert!(version() >> 32 > before >> 32, "SQLite's own number cannot make up for it");
            assert!(version() < 1 << 53, "JavaScript reads it exactly");
        }
    }

    #[test]
    fn restore_oldest_survives_when_retention_is_full() {
        // Blocker 1: retention=1 must not delete the chosen oldest restore source
        let dir = unique_dir("retain1");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let oldest = create_backup(&db, &backup_dir, 100, false).expect("oldest");
        std::thread::sleep(Duration::from_millis(20));
        {
            let guard = db.lock().unwrap();
            guard
                .insert_file("/videos/newer-marker.mp4", 7, None)
                .expect("marker");
        }
        let _newest = create_backup(&db, &backup_dir, 100, false).expect("newest");
        assert!(Path::new(&oldest.path).is_file());

        // Mutate live away from oldest snapshot
        {
            let guard = db.lock().unwrap();
            guard
                .insert_file("/videos/after.mp4", 1, None)
                .expect("after");
        }

        restore_from_backup(&db, Path::new(&oldest.path), &backup_dir, 1)
            .expect("restore oldest with retention=1");

        assert!(
            Path::new(&oldest.path).is_file(),
            "selected restore source must still exist after restore"
        );

        let guard = db.lock().unwrap();
        assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
        assert!(
            guard
                .get_file_by_path("/videos/newer-marker.mp4")
                .unwrap()
                .is_none(),
            "restored DB must match oldest snapshot"
        );
        assert!(guard.get_file_by_path("/videos/after.mp4").unwrap().is_none());
    }

    #[test]
    fn restore_reopen_failure_rolls_back_pre_replace() {
        // Blocker 2: injected reopen failure must restore original DB from .pre-replace
        let dir = unique_dir("reopen_fail");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let snapshot = create_backup(&db, &backup_dir, 10, false).expect("snapshot");
        {
            let guard = db.lock().unwrap();
            guard
                .insert_file("/videos/keep-me.mp4", 42, None)
                .expect("keep");
        }

        restore_fault::arm_fail_reopen();
        let err = restore_from_backup(&db, Path::new(&snapshot.path), &backup_dir, 10)
            .expect_err("injected reopen fail");
        restore_fault::clear();
        assert!(
            err.to_string().contains("injected") || err.to_string().contains("reopen"),
            "{err}"
        );

        let pre_replace = pre_replace_path(&db_path);
        assert!(
            !pre_replace.exists(),
            ".pre-replace must be consumed by rollback"
        );

        let guard = db.lock().unwrap();
        assert!(
            guard.get_file_by_path("/videos/keep-me.mp4").unwrap().is_some(),
            "original live data must survive reopen failure"
        );
        assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
    }

    #[test]
    fn restore_rejects_garbage_and_keeps_live_db() {
        let dir = unique_dir("bad");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);
        let garbage = dir.join("not-a-db.db");
        fs::write(&garbage, b"definitely not sqlite").unwrap();

        let err = restore_from_backup(&db, &garbage, &backup_dir, 10).expect_err("reject");
        let msg = err.to_string();
        assert!(
            msg.contains("SQLite") || msg.contains("合法") || msg.contains("檔頭"),
            "{msg}"
        );

        let guard = db.lock().unwrap();
        assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
    }

    /// Of the last version and of this one, whose notes about unfinished files are kept
    #[test]
    fn restore_accepts_backups_from_before_and_after_the_ingest_notes() {
        for (before, notes) in [(true, 0), (false, 1)] {
            let dir = unique_dir("versions");
            let (db, backups) = (seed_db(&dir.join("live.db")), dir.join("backups"));
            let old = dir.join("old.db");
            drop(seed_db(&old));
            let change = if before {
                "DROP TABLE RelinkedPaths; DROP TABLE UnfinishedFiles; PRAGMA user_version = 22;"
            } else {
                "INSERT INTO UnfinishedFiles SELECT id, 'missed' FROM Files;"
            };
            Connection::open(&old).unwrap().execute_batch(change).unwrap();

            restore_from_backup(&db, &old, &backups, 10).expect("restore");
            let guard = db.lock().unwrap();
            assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
            let count = |sql: &str| guard.conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
            assert_eq!(count("SELECT COUNT(*) FROM UnfinishedFiles"), notes);
            assert_eq!(count("PRAGMA user_version"), current_schema_user_version() as i64);
            assert_eq!(count("SELECT COUNT(*) FROM RelinkedPaths"), 0);
            let trigger = "SELECT COUNT(*) FROM sqlite_master WHERE name = 'unfinished_files_au_path'";
            assert_eq!(count(trigger), 1);
        }
    }

    #[test]
    fn restore_rejects_future_schema_version() {
        let dir = unique_dir("future");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let future = dir.join("future.db");
        {
            let conn = Connection::open(&future).unwrap();
            conn.execute_batch("CREATE TABLE t(x); PRAGMA user_version = 999;")
                .unwrap();
        }

        let err = restore_from_backup(&db, &future, &backup_dir, 10).expect_err("reject future");
        assert!(
            err.to_string().contains("過新") || err.to_string().contains("999"),
            "{err}"
        );
        let guard = db.lock().unwrap();
        assert!(guard.get_file_by_path("/videos/a.mp4").unwrap().is_some());
    }

    #[test]
    fn restore_rejects_empty_file() {
        let dir = unique_dir("empty");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);
        let empty = dir.join("empty.db");
        fs::write(&empty, b"").unwrap();
        let err = restore_from_backup(&db, &empty, &backup_dir, 10).expect_err("reject empty");
        assert!(err.to_string().contains("空"), "{err}");
    }

    #[test]
    fn auto_backup_schedule_gates() {
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert!(!should_run_auto_backup(
            BackupSchedule::Off,
            None,
            now,
            AutoBackupTrigger::Startup
        ));
        assert!(should_run_auto_backup(
            BackupSchedule::OnStartup,
            None,
            now,
            AutoBackupTrigger::Startup
        ));
        assert!(!should_run_auto_backup(
            BackupSchedule::OnStartup,
            None,
            now,
            AutoBackupTrigger::Scheduler
        ));
        let recent = system_time_to_ms(now) - 1000;
        assert!(!should_run_auto_backup(
            BackupSchedule::OnStartup,
            Some(recent),
            now,
            AutoBackupTrigger::Startup
        ));
        assert!(should_run_auto_backup(
            BackupSchedule::Daily,
            None,
            now,
            AutoBackupTrigger::Scheduler
        ));
        let same_day = system_time_to_ms(now) - 60_000;
        assert!(!should_run_auto_backup(
            BackupSchedule::Daily,
            Some(same_day),
            now,
            AutoBackupTrigger::Scheduler
        ));
    }

    #[test]
    fn resolve_backup_dir_defaults_under_app_data() {
        let app = PathBuf::from("/tmp/idam-app");
        assert_eq!(
            resolve_backup_dir(&app, ""),
            app.join(default_backups_subdir)
        );
        let custom = resolve_backup_dir(&app, "/custom/backups");
        assert!(custom.to_string_lossy().contains("custom"));
    }

    #[test]
    fn settings_roundtrip_backup_fields() {
        let dir = unique_dir("settings");
        let store = SettingsStore::new(&dir);
        let settings = AppSettings {
            backup_dir: dir.join("my-backups").to_string_lossy().to_string(),
            backup_retention_count: 0, // clamp to 1
            backup_schedule: BackupSchedule::Daily,
            last_auto_backup_at_ms: Some(42),
            ..AppSettings::default()
        };
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.backup_retention_count, 1);
        assert_eq!(loaded.backup_schedule, BackupSchedule::Daily);
        assert_eq!(loaded.last_auto_backup_at_ms, Some(42));
        assert!(!loaded.backup_dir.is_empty());
    }

    #[test]
    fn a_backup_clears_old_copies_that_were_cut_off() {
        let dir = unique_dir("cut_off");
        let db = seed_db(&dir.join("live.db"));
        let backups = dir.join("backups");
        fs::create_dir_all(&backups).unwrap();
        let days_ago = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400);
        let names = [
            ("intelligent-dam-backup-20260101-000000-000.db.tmp", 2, false),
            ("intelligent-dam-backup-20260101-000000-000.db.tmp-journal", 2, false),
            ("intelligent-dam-backup-20260102-000000-000.db.tmp", 0, true),
            ("something-else.db.tmp", 2, true),
        ];
        for (name, days, _) in names {
            let file = fs::File::create(backups.join(name)).unwrap();
            file.set_modified(days_ago(days)).unwrap();
        }
        create_backup(&db, &backups, 5, false).unwrap();
        for (name, _, stays) in names {
            assert_eq!(backups.join(name).exists(), stays, "{name}");
        }
    }
}
