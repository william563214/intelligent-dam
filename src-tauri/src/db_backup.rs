//! SQLite database backup retention scheduling and safe restore (#111)

use crate::database::{current_schema_user_version, Database};
use crate::settings::{BackupSchedule, SettingsStore};
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[allow(non_upper_case_globals)]
const backup_filename_prefix: &str = "intelligent-dam-backup-";

#[allow(non_upper_case_globals)]
const backup_filename_suffix: &str = ".db";

#[allow(non_upper_case_globals)]
const pre_restore_marker: &str = "-pre-restore";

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

/// Allocate a unique backup path under `dir`
pub fn allocate_backup_path(dir: &Path, now: SystemTime, pre_restore: bool) -> PathBuf {
    let stamp = format_backup_timestamp(now);
    let marker = if pre_restore { pre_restore_marker } else { "" };
    let primary = dir.join(format!(
        "{backup_filename_prefix}{stamp}{marker}{backup_filename_suffix}"
    ));
    if !primary.exists() {
        return primary;
    }
    // Collision: append numeric suffix (millisecond stamp still kept)
    for suffix in 2u32..10_000 {
        let candidate = dir.join(format!(
            "{backup_filename_prefix}{stamp}{marker}-{suffix}{backup_filename_suffix}"
        ));
        if !candidate.exists() {
            return candidate;
        }
    }
    // Extremely unlikely fallback uses nanos
    let nanos = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    dir.join(format!(
        "{backup_filename_prefix}{stamp}{marker}-{nanos}{backup_filename_suffix}"
    ))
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

/// Delete oldest backups beyond `retention` (keeps newest N)
pub fn enforce_retention(backup_dir: &Path, retention: u32) -> Result<usize> {
    let keep = retention.max(1) as usize;
    let rows = list_backups(backup_dir)?;
    if rows.len() <= keep {
        return Ok(0);
    }
    let mut deleted = 0usize;
    for old in rows.into_iter().skip(keep) {
        match fs::remove_file(&old.path) {
            Ok(()) => deleted += 1,
            Err(e) => {
                eprintln!(
                    "warn: failed to delete old backup {}: {e}",
                    old.path
                );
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

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| {
        anyhow!(
            "無法以 SQLite 開啟備份檔 {}: {e}（可能不是合法資料庫）",
            path.display()
        )
    })?;

    // integrity_check may return multiple rows when corrupted use first row
    let integrity: String = {
        let mut stmt = conn
            .prepare("PRAGMA integrity_check")
            .map_err(|e| anyhow!("integrity_check prepare {}: {e}", path.display()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| anyhow!("integrity_check query {}: {e}", path.display()))?;
        match rows.next() {
            Ok(Some(row)) => row.get::<_, String>(0).unwrap_or_default(),
            Ok(None) => String::new(),
            Err(e) => {
                bail!(
                    "備份檔完整性檢查失敗（無法讀取）: {} ({e})",
                    path.display()
                );
            }
        }
    };
    if integrity != "ok" {
        bail!(
            "備份檔完整性檢查失敗 (integrity_check={integrity}): {}",
            path.display()
        );
    }

    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| anyhow!("讀取 user_version 失敗 {}: {e}", path.display()))?;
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
    Ok(())
}

fn log_db_message(
    db: &Arc<Mutex<Database>>,
    category: &str,
    path: Option<&str>,
    message: &str,
    detail: Option<&str>,
) {
    if let Ok(guard) = db.lock() {
        if let Err(e) = guard.insert_error_log(category, None, path, message, detail) {
            eprintln!("db_backup: failed to write ErrorLog: {e}");
        }
    }
}

/// Create a backup of the live database using the online Backup API
pub fn create_backup(
    db: &Arc<Mutex<Database>>,
    backup_dir: &Path,
    retention: u32,
    pre_restore: bool,
) -> Result<BackupResult> {
    fs::create_dir_all(backup_dir)
        .with_context(|| format!("create backup dir {}", backup_dir.display()))?;

    let dest = allocate_backup_path(backup_dir, SystemTime::now(), pre_restore);
    let dest_str = dest.to_string_lossy().to_string();

    // Prefer secondary connection so the app Mutex is not held for the whole copy
    let src_path = {
        let guard = db
            .lock()
            .map_err(|e| anyhow!("Database lock error: {e}"))?;
        if guard.is_memory() {
            // In-memory tests: backup through the live connection under lock
            guard
                .online_backup_to(&dest)
                .with_context(|| format!("online backup to {}", dest.display()))?;
            None
        } else {
            Some(guard.path().to_path_buf())
        }
    };

    if let Some(src) = src_path {
        Database::online_backup_via_secondary(&src, &dest)
            .with_context(|| format!("online backup {} → {}", src.display(), dest.display()))?;
    }

    let size_bytes = fs::metadata(&dest)
        .with_context(|| format!("stat backup {}", dest.display()))?
        .len();
    let deleted_old_count = enforce_retention(backup_dir, retention).unwrap_or(0);
    let file_name = dest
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

/// Replace live DB file with `backup_path` after validation and a pre-restore backup
///
/// On Windows the live SQLite connection MUST be closed before rename/copy
pub fn restore_from_backup(
    db: &Arc<Mutex<Database>>,
    backup_path: &Path,
    backup_dir: &Path,
    retention: u32,
) -> Result<BackupResult> {
    validate_backup_file(backup_path).inspect_err(|e| {
        log_db_message(
            db,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore rejected: backup validation failed",
            Some(&e.to_string()),
        );
    })?;

    // Safety backup of current DB while connection is still open
    let pre = create_backup(db, backup_dir, retention, true).inspect_err(|e| {
        log_db_message(
            db,
            error_log_category_restore,
            None,
            "restore aborted: failed to create pre-restore backup",
            Some(&e.to_string()),
        );
    })?;

    let live_path = {
        let guard = db
            .lock()
            .map_err(|e| anyhow!("Database lock error: {e}"))?;
        if guard.is_memory() {
            bail!("無法對 in-memory 資料庫執行還原");
        }
        guard.path().to_path_buf()
    };

    // Stage the replacement beside the live DB first so failure leaves live intact
    let staged = live_path.with_extension("db.restore-staging");
    if staged.exists() {
        let _ = fs::remove_file(&staged);
    }
    fs::copy(backup_path, &staged).with_context(|| {
        format!(
            "copy backup {} → staging {}",
            backup_path.display(),
            staged.display()
        )
    })?;

    // Close live connection (required on Windows before replace)
    {
        let mut guard = db
            .lock()
            .map_err(|e| anyhow!("Database lock error: {e}"))?;
        let placeholder = Database::new(":memory:").context("open placeholder db")?;
        let old = std::mem::replace(&mut *guard, placeholder);
        if let Err(e) = old.close() {
            // Try to reopen original so callers keep a usable handle
            match Database::new(live_path.to_str().unwrap_or("")) {
                Ok(reopened) => {
                    *guard = reopened;
                }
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
    }

    // Live handle is closed replace files then reopen into the mutex
    let replace_result = (|| -> Result<()> {
        let backup_of_live = live_path.with_extension("db.pre-replace");
        if backup_of_live.exists() {
            let _ = fs::remove_file(&backup_of_live);
        }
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
            Ok(()) => {
                let _ = fs::remove_file(&backup_of_live);
                Ok(())
            }
            Err(rename_err) => {
                // Fall back to copy into place
                match fs::copy(&staged, &live_path) {
                    Ok(_) => {
                        let _ = fs::remove_file(&staged);
                        let _ = fs::remove_file(&backup_of_live);
                        Ok(())
                    }
                    Err(copy_err) => {
                        // Restore previous live file if we moved it aside
                        if backup_of_live.exists() {
                            let _ = fs::remove_file(&live_path);
                            let _ = fs::rename(&backup_of_live, &live_path);
                        }
                        Err(anyhow!(
                            "替換資料庫失敗 (rename: {rename_err}; copy: {copy_err})"
                        ))
                    }
                }
            }
        }
    })();

    if let Err(e) = replace_result {
        // Reopen whatever is at live_path (hopefully original)
        remove_sidecars(&live_path);
        let mut guard = db
            .lock()
            .map_err(|lock_err| anyhow!("Database lock error after failed replace: {lock_err}"))?;
        match Database::new(
            live_path
                .to_str()
                .ok_or_else(|| anyhow!("db path is not utf-8"))?,
        ) {
            Ok(reopened) => *guard = reopened,
            Err(reopen_err) => {
                log_db_message(
                    db,
                    error_log_category_restore,
                    Some(&live_path.to_string_lossy()),
                    "restore failed and could not reopen database",
                    Some(&format!("{e:#}; reopen={reopen_err}")),
                );
            }
        }
        let _ = fs::remove_file(&staged);
        log_db_message(
            db,
            error_log_category_restore,
            Some(&backup_path.to_string_lossy()),
            "restore failed during file replace",
            Some(&format!("{e:#}")),
        );
        return Err(e);
    }

    remove_sidecars(&live_path);
    {
        let mut guard = db
            .lock()
            .map_err(|e| anyhow!("Database lock error: {e}"))?;
        let reopened = Database::new(
            live_path
                .to_str()
                .ok_or_else(|| anyhow!("db path is not utf-8"))?,
        )
        .with_context(|| format!("reopen database after restore {}", live_path.display()))?;
        *guard = reopened;
    }

    log_db_message(
        db,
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
        let settings = store.load().unwrap_or_default();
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
        let mut settings = store.load().unwrap_or_default();
        settings.last_auto_backup_at_ms = Some(system_time_to_ms(now));
        store
            .save(&settings)
            .with_context(|| "persist last_auto_backup_at_ms")?;
    }

    Ok(Some(result))
}

/// Background poller for daily automatic backups
pub fn spawn_backup_scheduler(db: Arc<Mutex<Database>>, app_data_dir: PathBuf) {
    std::thread::Builder::new()
        .name("idam-db-backup".into())
        .spawn(move || {
            // Own SettingsStore path handle (atomic JSON replace is safe across instances)
            let settings_store = Mutex::new(SettingsStore::new(&app_data_dir));
            loop {
                std::thread::sleep(schedule_poll_interval);
                match maybe_run_auto_backup(&db, &settings_store, AutoBackupTrigger::Scheduler) {
                    Ok(Some(result)) => {
                        eprintln!(
                            "info: scheduled database backup created at {}",
                            result.path
                        );
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("warn: scheduled database backup failed: {e:#}");
                        log_db_message(
                            &db,
                            error_log_category_backup,
                            None,
                            "scheduled database backup failed",
                            Some(&format!("{e:#}")),
                        );
                    }
                }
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
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.temp/tests");
        let _ = fs::create_dir_all(&root);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let n = test_counter.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!(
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
        let a = allocate_backup_path(&dir, now, false);
        let name = a.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(backup_filename_prefix), "{name}");
        assert!(name.ends_with(".db"), "{name}");
        assert!(name.contains("-123"), "millis in name: {name}");
        fs::write(&a, b"x").unwrap();
        let b = allocate_backup_path(&dir, now, false);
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
            // Ensure distinct mtime ordering on coarse FS
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = list_backups(&backup_dir).expect("list");
        assert!(before.len() >= 4);
        let deleted = enforce_retention(&backup_dir, 2).expect("retain");
        assert!(deleted >= 2);
        let after = list_backups(&backup_dir).expect("list2");
        assert_eq!(after.len(), 2);
        // Newest two survive
        assert_eq!(after[0].file_name, before[0].file_name);
        assert_eq!(after[1].file_name, before[1].file_name);
    }

    #[test]
    fn restore_replaces_data_and_writes_pre_restore_backup() {
        let dir = unique_dir("restore");
        let db_path = dir.join("live.db");
        let backup_dir = dir.join("backups");
        let db = seed_db(&db_path);

        let snapshot = create_backup(&db, &backup_dir, 10, false).expect("snapshot");

        // Mutate live DB after snapshot
        {
            let guard = db.lock().unwrap();
            guard
                .insert_file("/videos/b.mp4", 99, None)
                .expect("insert b");
        }

        let pre = restore_from_backup(
            &db,
            Path::new(&snapshot.path),
            &backup_dir,
            10,
        )
        .expect("restore");
        assert!(pre.file_name.contains(pre_restore_marker));
        assert!(Path::new(&pre.path).is_file());

        let guard = db.lock().unwrap();
        assert!(
            guard
                .get_file_by_path("/videos/a.mp4")
                .unwrap()
                .is_some()
        );
        assert!(
            guard
                .get_file_by_path("/videos/b.mp4")
                .unwrap()
                .is_none(),
            "post-snapshot row must disappear after restore"
        );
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
}
