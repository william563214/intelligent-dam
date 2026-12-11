//! Open library files with the OS default player and reveal them in the explorer (#133).
//!
//! Security boundary: the frontend only invokes our Tauri commands with a
//! `file_id`. We look up the path from the library DB, reject missing or
//! invalid paths, then call `tauri-plugin-opener` free functions / OpenerExt
//! from Rust. Capabilities gate webview IPC to *plugin* commands
//! (`plugin:opener|open_path` etc.); they do **not** apply to these Rust-side
//! calls. Therefore we intentionally do **not** grant
//! `opener:allow-open-path` to the webview — the frontend never opens
//! arbitrary paths via the opener plugin.

use crate::database::Database;
use std::path::{Path, PathBuf};

#[allow(non_upper_case_globals)]
const err_empty_path: &str = "檔案路徑無效（空白）";

/// Look up a library row and ensure its path exists on disk as a file.
pub fn resolve_existing_library_path(db: &Database, file_id: i64) -> Result<PathBuf, String> {
    let file = db
        .get_file_by_id(file_id)
        .map_err(|e| format!("找不到片庫檔案記錄（id={file_id}）：{e}"))?;
    let trimmed = file.path.trim();
    if trimmed.is_empty() {
        return Err(format!("{err_empty_path}（id={file_id}）"));
    }
    let path = PathBuf::from(trimmed);
    if !path.exists() {
        return Err(format!("檔案路徑不存在或已失效：{}", path.display()));
    }
    if !path.is_file() {
        return Err(format!("檔案路徑無效（不是一般檔案）：{}", path.display()));
    }
    Ok(path)
}

/// OS open / reveal side effects (injectable in unit tests).
pub trait PathOpener {
    fn open_with_default_player(&self, path: &Path) -> Result<(), String>;
    fn reveal_in_explorer(&self, path: &Path) -> Result<(), String>;
}

/// Production opener via `tauri-plugin-opener` (no capability scope).
pub struct SystemPathOpener;

impl PathOpener for SystemPathOpener {
    fn open_with_default_player(&self, path: &Path) -> Result<(), String> {
        tauri_plugin_opener::open_path(path, None::<&str>)
            .map_err(|e| format!("無法用預設播放器開啟：{e}"))
    }

    fn reveal_in_explorer(&self, path: &Path) -> Result<(), String> {
        tauri_plugin_opener::reveal_item_in_dir(path)
            .map_err(|e| format!("無法在檔案總管顯示：{e}"))
    }
}

/// Test helper: resolve + open + record play in one call (#109).
/// Production commands split the DB mutex around the opener instead.
#[cfg(test)]
fn open_library_file_with_default_player<O: PathOpener>(
    db: &Database,
    file_id: i64,
    opener: &O,
) -> Result<(), String> {
    let path = resolve_existing_library_path(db, file_id)?;
    opener.open_with_default_player(&path)?;
    db.record_file_play(file_id)
        .map_err(|e| format!("更新播放紀錄失敗：{e}"))?;
    Ok(())
}

/// Test helper: resolve + reveal without touching play stats (#109).
#[cfg(test)]
fn reveal_library_file_in_explorer<O: PathOpener>(
    db: &Database,
    file_id: i64,
    opener: &O,
) -> Result<(), String> {
    let path = resolve_existing_library_path(db, file_id)?;
    opener.reveal_in_explorer(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn open_memory_db() -> Database {
        Database::new(":memory:").expect("open memory db")
    }

    fn ensure_temp_tests_dir() -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".temp")
            .join("tests");
        fs::create_dir_all(&dir).expect("mkdir .temp/tests");
        dir
    }

    fn unique_temp_file(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        ensure_temp_tests_dir().join(format!(
            "file-open-{label}-{}-{}.bin",
            std::process::id(),
            nanos
        ))
    }

    struct RecordingOpener {
        opened: Mutex<Vec<PathBuf>>,
        revealed: Mutex<Vec<PathBuf>>,
        fail_open: bool,
        fail_reveal: bool,
    }

    impl RecordingOpener {
        fn new() -> Self {
            Self {
                opened: Mutex::new(Vec::new()),
                revealed: Mutex::new(Vec::new()),
                fail_open: false,
                fail_reveal: false,
            }
        }
    }

    impl PathOpener for RecordingOpener {
        fn open_with_default_player(&self, path: &Path) -> Result<(), String> {
            if self.fail_open {
                return Err("simulated open failure".to_string());
            }
            self.opened.lock().expect("lock").push(path.to_path_buf());
            Ok(())
        }

        fn reveal_in_explorer(&self, path: &Path) -> Result<(), String> {
            if self.fail_reveal {
                return Err("simulated reveal failure".to_string());
            }
            self.revealed.lock().expect("lock").push(path.to_path_buf());
            Ok(())
        }
    }

    #[test]
    fn resolve_rejects_missing_library_id() {
        let db = open_memory_db();
        let err = resolve_existing_library_path(&db, 999_999).expect_err("missing id");
        assert!(err.contains("找不到片庫檔案記錄"), "{err}");
        assert!(err.contains("999999"), "{err}");
    }

    #[test]
    fn resolve_rejects_empty_path() {
        let db = open_memory_db();
        let id = db.insert_file("   ", 1, None).expect("insert empty path");
        let err = resolve_existing_library_path(&db, id).expect_err("empty");
        assert!(
            err.contains(err_empty_path) || err.contains("空白"),
            "{err}"
        );
    }

    #[test]
    fn resolve_rejects_missing_on_disk() {
        let db = open_memory_db();
        let ghost = unique_temp_file("missing");
        let _ = fs::remove_file(&ghost);
        let id = db
            .insert_file(ghost.to_str().unwrap(), 10, None)
            .expect("insert");
        let err = resolve_existing_library_path(&db, id).expect_err("missing file");
        assert!(err.contains("不存在或已失效"), "{err}");
        assert!(
            err.contains(ghost.file_name().unwrap().to_str().unwrap()),
            "{err}"
        );
    }

    #[test]
    fn resolve_rejects_directory_path() {
        let db = open_memory_db();
        let dir = ensure_temp_tests_dir().join(format!(
            "file-open-dir-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let id = db
            .insert_file(dir.to_str().unwrap(), 0, None)
            .expect("insert dir path");
        let err = resolve_existing_library_path(&db, id).expect_err("dir");
        assert!(err.contains("不是一般檔案"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_ok_for_existing_file() {
        let db = open_memory_db();
        let path = unique_temp_file("ok");
        fs::write(&path, b"video-bytes").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 11, None)
            .expect("insert");
        let resolved = resolve_existing_library_path(&db, id).expect("resolve");
        assert_eq!(resolved, path);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn open_calls_opener_only_after_path_ok() {
        let db = open_memory_db();
        let path = unique_temp_file("open-ok");
        fs::write(&path, b"x").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 1, None)
            .expect("insert");
        let opener = RecordingOpener::new();
        open_library_file_with_default_player(&db, id, &opener).expect("open");
        let opened = opener.opened.lock().expect("lock");
        assert_eq!(opened.as_slice(), &[path.clone()]);
        assert!(opener.revealed.lock().expect("lock").is_empty());
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 1);
        assert!(row.last_played_at.is_some());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn open_does_not_call_opener_when_missing() {
        let db = open_memory_db();
        let ghost = unique_temp_file("open-missing");
        let _ = fs::remove_file(&ghost);
        let id = db
            .insert_file(ghost.to_str().unwrap(), 1, None)
            .expect("insert");
        let opener = RecordingOpener::new();
        let err = open_library_file_with_default_player(&db, id, &opener).expect_err("missing");
        assert!(err.contains("不存在或已失效"), "{err}");
        assert!(opener.opened.lock().expect("lock").is_empty());
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 0);
        assert!(row.last_played_at.is_none());
    }

    #[test]
    fn open_does_not_record_play_when_opener_fails() {
        let db = open_memory_db();
        let path = unique_temp_file("open-fail");
        fs::write(&path, b"z").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 1, None)
            .expect("insert");
        let mut opener = RecordingOpener::new();
        opener.fail_open = true;
        let err = open_library_file_with_default_player(&db, id, &opener).expect_err("fail");
        assert!(err.contains("simulated open failure"), "{err}");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 0);
        assert!(row.last_played_at.is_none());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reveal_does_not_increment_play_count() {
        let db = open_memory_db();
        let path = unique_temp_file("reveal-no-play");
        fs::write(&path, b"y").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 1, None)
            .expect("insert");
        let opener = RecordingOpener::new();
        reveal_library_file_in_explorer(&db, id, &opener).expect("reveal");
        let row = db.get_file_by_id(id).expect("row");
        assert_eq!(row.play_count, 0);
        assert!(row.last_played_at.is_none());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reveal_calls_opener_only_after_path_ok() {
        let db = open_memory_db();
        let path = unique_temp_file("reveal-ok");
        fs::write(&path, b"y").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 1, None)
            .expect("insert");
        let opener = RecordingOpener::new();
        reveal_library_file_in_explorer(&db, id, &opener).expect("reveal");
        let revealed = opener.revealed.lock().expect("lock");
        assert_eq!(revealed.as_slice(), &[path.clone()]);
        assert!(opener.opened.lock().expect("lock").is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reveal_surfaces_opener_failure() {
        let db = open_memory_db();
        let path = unique_temp_file("reveal-fail");
        fs::write(&path, b"z").expect("write");
        let id = db
            .insert_file(path.to_str().unwrap(), 1, None)
            .expect("insert");
        let mut opener = RecordingOpener::new();
        opener.fail_reveal = true;
        let err = reveal_library_file_in_explorer(&db, id, &opener).expect_err("fail");
        assert!(err.contains("simulated reveal failure"), "{err}");
        let _ = fs::remove_file(&path);
    }
}
