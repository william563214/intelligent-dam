//! Application log level + optional file sink (#98)
//!
//! Writes to stderr always (subject to level) and optionally to
//! `logs/intelligent-dam.log` under app data with simple size rotation
//! Secrets passed at configure time are redacted before write

use crate::settings::{
    clamp_log_level, redact_secrets, settings_secrets, AppSettings, LogLevel,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[allow(non_upper_case_globals)]
const log_subdir: &str = "logs";

#[allow(non_upper_case_globals)]
const log_filename: &str = "intelligent-dam.log";

#[allow(non_upper_case_globals)]
const log_rotated_filename: &str = "intelligent-dam.log.1";

/// Rotate when the active log exceeds this size (bytes)
#[allow(non_upper_case_globals)]
const max_log_file_bytes: u64 = 5 * 1024 * 1024;

struct LoggerState {
    level: LogLevel,
    to_file: bool,
    log_path: PathBuf,
    rotated_path: PathBuf,
    secrets: Vec<String>,
}

#[allow(non_upper_case_globals)]
static logger_state: Mutex<Option<LoggerState>> = Mutex::new(None);

fn level_rank(level: LogLevel) -> u8 {
    match level {
        LogLevel::Error => 1,
        LogLevel::Warn => 2,
        LogLevel::Info => 3,
        LogLevel::Debug => 4,
        LogLevel::Trace => 5,
    }
}

fn level_label(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "ERROR",
        LogLevel::Warn => "WARN",
        LogLevel::Info => "INFO",
        LogLevel::Debug => "DEBUG",
        LogLevel::Trace => "TRACE",
    }
}

fn resolve_log_paths(app_data_dir: &Path) -> (PathBuf, PathBuf) {
    let dir = app_data_dir.join(log_subdir);
    (
        dir.join(log_filename),
        dir.join(log_rotated_filename),
    )
}

fn rotate_if_needed(log_path: &Path, rotated_path: &Path) {
    let Ok(meta) = fs::metadata(log_path) else {
        return;
    };
    if meta.len() < max_log_file_bytes {
        return;
    }
    let _ = fs::remove_file(rotated_path);
    let _ = fs::rename(log_path, rotated_path);
}

fn append_line(log_path: &Path, rotated_path: &Path, line: &str) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_if_needed(log_path, rotated_path);
    let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    else {
        return;
    };
    let _ = writeln!(file, "{line}");
    let _ = file.flush();
}

fn format_line(level: LogLevel, message: &str) -> String {
    // Keep timestamps simple and local-timezone free for stable tests
    let ts = chrono_like_now();
    format!("{ts} [{}] {message}", level_label(level))
}

fn chrono_like_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ok = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{ok}")
}

/// Configure logger from app settings (startup + after save)
pub fn configure(app_data_dir: &Path, settings: &AppSettings) {
    crate::error_report::configure(settings.error_reports_enabled);
    let level = clamp_log_level(settings.log_level);
    let (log_path, rotated_path) = resolve_log_paths(app_data_dir);
    let secrets: Vec<String> = settings_secrets(settings)
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if let Ok(mut guard) = logger_state.lock() {
        *guard = Some(LoggerState {
            level,
            to_file: settings.log_to_file,
            log_path,
            rotated_path,
            secrets,
        });
    }
}

/// Emit a log line when at or below the configured verbosity
pub fn write(level: LogLevel, message: &str) {
    let Ok(guard) = logger_state.lock() else {
        return;
    };
    let Some(state) = guard.as_ref() else {
        // Not configured yet: still print errors/warns to stderr
        if level_rank(level) <= level_rank(LogLevel::Warn) {
            eprintln!("[{}] {message}", level_label(level));
        }
        return;
    };
    if level_rank(level) > level_rank(state.level) {
        return;
    }
    let secret_refs: Vec<&str> = state.secrets.iter().map(|s| s.as_str()).collect();
    let safe = redact_secrets(message, &secret_refs);
    let line = format_line(level, &safe);
    match level {
        LogLevel::Error | LogLevel::Warn => eprintln!("{line}"),
        _ => eprintln!("{line}"),
    }
    if state.to_file {
        append_line(&state.log_path, &state.rotated_path, &line);
    }
}

pub fn info(message: &str) {
    write(LogLevel::Info, message);
}

pub fn warn(message: &str) {
    write(LogLevel::Warn, message);
}

#[cfg(test)]
fn log_file_path(app_data_dir: &Path) -> PathBuf {
    resolve_log_paths(app_data_dir).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;
    use std::env;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex as StdMutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[allow(non_upper_case_globals)]
    static test_counter: AtomicU64 = AtomicU64::new(0);

    /// Global logger state is process-wide serialize these tests
    #[allow(non_upper_case_globals)]
    static test_lock: StdMutex<()> = StdMutex::new(());

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = test_counter.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "idam_app_log_{}_{}_{}_{}",
            label,
            std::process::id(),
            nanos,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_sink_writes_and_redacts_secrets() {
        let _guard = test_lock.lock().unwrap();
        let dir = unique_dir("redact");
        let mut settings = AppSettings::default();
        settings.log_to_file = true;
        settings.log_level = LogLevel::Info;
        settings.stashdb_api_key = "secret-key-xyz".to_string();
        configure(&dir, &settings);
        info("hello secret-key-xyz world");
        let path = log_file_path(&dir);
        let content = fs::read_to_string(&path).expect("log file");
        assert!(content.contains("hello"));
        assert!(content.contains("[REDACTED]"));
        assert!(!content.contains("secret-key-xyz"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_filters_debug_when_info() {
        let _guard = test_lock.lock().unwrap();
        let dir = unique_dir("filter");
        let mut settings = AppSettings::default();
        settings.log_to_file = true;
        settings.log_level = LogLevel::Info;
        configure(&dir, &settings);
        write(LogLevel::Debug, "should-not-appear");
        info("should-appear");
        let content = fs::read_to_string(log_file_path(&dir)).expect("log file");
        assert!(content.contains("should-appear"));
        assert!(!content.contains("should-not-appear"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_when_file_exceeds_cap() {
        let _guard = test_lock.lock().unwrap();
        let dir = unique_dir("rotate");
        let mut settings = AppSettings::default();
        settings.log_to_file = true;
        settings.log_level = LogLevel::Trace;
        configure(&dir, &settings);
        let path = log_file_path(&dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        // Pre-fill just under rotate threshold then force over via append helper
        let filler = "x".repeat((max_log_file_bytes as usize) + 16);
        fs::write(&path, &filler).unwrap();
        info("after-rotate");
        let rotated = dir.join(log_subdir).join(log_rotated_filename);
        assert!(rotated.exists(), "rotated sibling must exist");
        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("after-rotate"));
        assert!(!fresh.contains(&filler));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_file_sink_skips_disk() {
        let _guard = test_lock.lock().unwrap();
        let dir = unique_dir("nofile");
        let mut settings = AppSettings::default();
        settings.log_to_file = false;
        settings.log_level = LogLevel::Info;
        configure(&dir, &settings);
        info("only-stderr");
        assert!(!log_file_path(&dir).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
