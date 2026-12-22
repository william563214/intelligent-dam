//! Smart lists: named library queries evaluated live, so new files join automatically

use crate::database::{Database, LibraryQuery};
use rusqlite::{params, OptionalExtension, Result as SqliteResult, Row};
use serde::{Deserialize, Serialize};

pub const ORIGIN_USER: &str = "user";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartList {
    pub id: i64,
    pub name: String,
    pub query: LibraryQuery,
    /// `user` or `ai`
    pub origin: String,
    pub created_at: String,
    pub updated_at: String,
}

fn map_smart_list(row: &Row<'_>) -> SqliteResult<SmartList> {
    let raw: String = row.get(2)?;
    let query = serde_json::from_str(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(SmartList {
        id: row.get(0)?,
        name: row.get(1)?,
        query,
        origin: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

const COLUMNS: &str = "id, name, query_json, origin, created_at, updated_at";

/// Paging belongs to the view, not to the saved condition
fn query_json(query: &LibraryQuery) -> Result<String, String> {
    let mut query = query.clone();
    query.page = None;
    query.page_size = None;
    serde_json::to_string(&query).map_err(|e| format!("無法儲存片單條件: {e}"))
}

fn clean_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("片單名稱不可空白".into());
    }
    Ok(name)
}

fn write_error(err: rusqlite::Error) -> String {
    if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
        "已有同名片單，請換一個名稱".into()
    } else {
        format!("儲存片單失敗: {err}")
    }
}

impl Database {
    pub(crate) fn install_smart_lists_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS SmartLists (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL COLLATE NOCASE UNIQUE,
                query_json TEXT NOT NULL,
                origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('user', 'ai')),
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );",
        )
    }

    pub fn list_smart_lists(&self) -> SqliteResult<Vec<SmartList>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM SmartLists ORDER BY name COLLATE NOCASE, id"
        ))?;
        let rows = stmt.query_map([], map_smart_list)?;
        rows.collect()
    }

    pub fn get_smart_list(&self, id: i64) -> SqliteResult<Option<SmartList>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM SmartLists WHERE id = ?1"),
                params![id],
                map_smart_list,
            )
            .optional()
    }

    pub fn create_smart_list(
        &self,
        name: &str,
        query: &LibraryQuery,
        origin: &str,
    ) -> Result<SmartList, String> {
        self.conn
            .execute(
                "INSERT INTO SmartLists (name, query_json, origin) VALUES (?1, ?2, ?3)",
                params![clean_name(name)?, query_json(query)?, origin],
            )
            .map_err(write_error)?;
        self.require_smart_list(self.conn.last_insert_rowid())
    }

    /// `None` keeps the current name / condition
    pub fn update_smart_list(
        &self,
        id: i64,
        name: Option<&str>,
        query: Option<&LibraryQuery>,
    ) -> Result<SmartList, String> {
        let name = name.map(clean_name).transpose()?;
        let json = query.map(query_json).transpose()?;
        self.conn
            .execute(
                "UPDATE SmartLists
                 SET name = COALESCE(?2, name),
                     query_json = COALESCE(?3, query_json),
                     updated_at = CURRENT_TIMESTAMP
                 WHERE id = ?1",
                params![id, name, json],
            )
            .map_err(write_error)?;
        self.require_smart_list(id)
    }

    pub fn delete_smart_list(&self, id: i64) -> SqliteResult<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM SmartLists WHERE id = ?1", params![id])?
            > 0)
    }

    fn require_smart_list(&self, id: i64) -> Result<SmartList, String> {
        self.get_smart_list(id)
            .map_err(|e| format!("讀取片單失敗: {e}"))?
            .ok_or_else(|| "找不到這個片單，可能已被刪除".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::FileMediaInfoUpdate;

    fn db() -> Database {
        Database::new(":memory:").expect("db")
    }

    fn add(db: &Database, path: &str, size: u64, media: (i32, i32, &str, f64)) -> i64 {
        let id = db.insert_file(path, size, None).expect("insert");
        db.update_file_media_info(
            id,
            &FileMediaInfoUpdate {
                width: Some(media.0),
                height: Some(media.1),
                video_codec: Some(media.2.into()),
                duration: Some(media.3),
                ..Default::default()
            },
        )
        .expect("media");
        id
    }

    fn ids(db: &Database, query: LibraryQuery) -> Vec<i64> {
        let mut ids = db.list_filtered_file_ids(&query).expect("query");
        ids.sort_unstable();
        ids
    }

    #[test]
    fn media_filters_match_bounds_and_skip_unknown() {
        let db = db();
        let uhd = add(&db, "/v/a.mp4", 5_000, (3840, 1600, "hevc", 7200.0));
        let hd = add(&db, "/v/b.mp4", 1_000, (1280, 720, "h264", 600.0));
        let unknown = db.insert_file("/v/c.mp4", 10, None).expect("insert");
        db.conn
            .execute(
                "UPDATE Files SET rating = 5, play_count = 2,
                 last_played_at = datetime('now', '-40 days') WHERE id = ?1",
                params![uhd],
            )
            .unwrap();
        db.conn
            .execute(
                "UPDATE Files SET play_count = 1, last_played_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![hd],
            )
            .unwrap();

        let q = LibraryQuery::default;
        let cases: Vec<(LibraryQuery, Vec<i64>)> = vec![
            (LibraryQuery { min_long_side: Some(3200), ..q() }, vec![uhd]),
            (LibraryQuery { max_long_side: Some(3200), ..q() }, vec![hd]),
            (LibraryQuery { min_rating: Some(4), ..q() }, vec![uhd]),
            (LibraryQuery { unrated: Some(true), ..q() }, vec![hd, unknown]),
            (LibraryQuery { video_codec: Some(" HEVC ".into()), ..q() }, vec![uhd]),
            (LibraryQuery { min_duration: Some(600.0), max_duration: Some(700.0), ..q() }, vec![hd]),
            (LibraryQuery { min_size: Some(1_000), max_size: Some(1_000), ..q() }, vec![hd]),
            (LibraryQuery { played: Some(false), ..q() }, vec![unknown]),
            (LibraryQuery { played: Some(true), ..q() }, vec![uhd, hd]),
            (LibraryQuery { not_played_days: Some(30), ..q() }, vec![uhd, unknown]),
        ];
        for (query, expected) in cases {
            let label = format!("{query:?}");
            assert_eq!(ids(&db, query), expected, "{label}");
        }
    }

    #[test]
    fn smart_list_crud_is_live_and_drops_paging() {
        let db = db();
        let query = LibraryQuery {
            min_long_side: Some(3200),
            page: Some(7),
            ..Default::default()
        };
        let list = db.create_smart_list(" 4K ", &query, ORIGIN_USER).expect("create");
        assert_eq!(list.name, "4K");
        assert_eq!(list.query.page, None);
        assert!(ids(&db, list.query.clone()).is_empty());
        let id = add(&db, "/v/new.mp4", 1, (3840, 2160, "hevc", 1.0));
        assert_eq!(ids(&db, list.query.clone()), vec![id]);

        assert!(db.create_smart_list("4k", &query, ORIGIN_USER).unwrap_err().contains("同名"));
        assert!(db.create_smart_list("  ", &query, ORIGIN_USER).is_err());

        let renamed = db.update_smart_list(list.id, Some("超高畫質"), None).expect("rename");
        assert_eq!(renamed.query.min_long_side, Some(3200));
        assert!(db.update_smart_list(999, Some("x"), None).is_err());
        assert!(db.delete_smart_list(list.id).unwrap());
        assert!(db.list_smart_lists().unwrap().is_empty());
    }

    #[test]
    fn upgrades_from_v17_and_keeps_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let path = path.to_str().unwrap();
        let id = {
            let db = Database::new(path).unwrap();
            let id = db.insert_file("/v/keep.mp4", 1, None).unwrap();
            db.conn
                .execute_batch("DROP TABLE SmartLists; PRAGMA user_version = 17;")
                .unwrap();
            id
        };
        let db = Database::new(path).unwrap();
        assert_eq!(
            db.read_user_version().unwrap(),
            crate::database::current_schema_user_version()
        );
        // Windows stores the path with backslashes
        let kept = db.get_file_by_id(id).unwrap().path.replace('\\', "/");
        assert_eq!(kept, "/v/keep.mp4");
        assert!(db.list_smart_lists().unwrap().is_empty());
    }
}
