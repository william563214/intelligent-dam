//! What an AI assistant may change: add tags (undoable batches) and propose
//! title / studio / actors into the existing review list. Nothing here touches files.

use crate::database::Database;
use crate::metadata_merge::{self, collection_compare_key, tag_category};
use crate::name_aliases::NameKind;
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const AI_SOURCE: &str = "ai";
const MAX_TAG_CHARS: usize = 50;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagRequest {
    pub id: i64,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagOutcome {
    /// None when nothing was added
    pub batch_id: Option<i64>,
    pub added: usize,
    /// file id -> reason
    pub skipped: Vec<(i64, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTagBatch {
    pub id: i64,
    pub created_at: String,
    pub file_count: usize,
    pub tag_names: Vec<String>,
}

fn db_error(err: rusqlite::Error) -> String {
    format!("資料庫操作失敗: {err}")
}

impl Database {
    pub(crate) fn install_ai_access_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS AiTagBatches (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS AiTagItems (
                batch_id INTEGER NOT NULL REFERENCES AiTagBatches(id) ON DELETE CASCADE,
                file_id INTEGER NOT NULL REFERENCES Files(id) ON DELETE CASCADE,
                tag_id INTEGER NOT NULL REFERENCES Tags(id) ON DELETE CASCADE,
                created_tag INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (batch_id, file_id, tag_id)
            );
            CREATE INDEX IF NOT EXISTS idx_ai_tag_items_file ON AiTagItems(file_id);",
        )
    }

    /// Add tags to files as one undoable batch; existing and locked tags stay as they are
    pub fn add_ai_tags(&self, requests: &[TagRequest]) -> Result<TagOutcome, String> {
        for name in requests.iter().flat_map(|r| &r.tags) {
            let length = name.trim().chars().count();
            if length == 0 || length > MAX_TAG_CHARS {
                return Err(format!("標籤長度必須是 1 到 {MAX_TAG_CHARS} 個字"));
            }
        }
        let tx = self.immediate_tx().map_err(db_error)?;
        let outcome = self.add_ai_tags_in_tx(requests).map_err(db_error)?;
        if outcome.batch_id.is_some() {
            tx.commit().map_err(db_error)?;
        }
        Ok(outcome)
    }

    fn add_ai_tags_in_tx(&self, requests: &[TagRequest]) -> SqliteResult<TagOutcome> {
        // Reuse the user's spelling when only case or width differs
        let mut known: HashMap<String, i64> = self
            .list_tags(Some(tag_category))?
            .into_iter()
            .map(|tag| (collection_compare_key(&tag.name), tag.id))
            .collect();
        let mut outcome = TagOutcome::default();
        self.conn.execute("INSERT INTO AiTagBatches DEFAULT VALUES", [])?;
        let batch_id = self.conn.last_insert_rowid();
        for request in requests {
            if self.library_path(Some(request.id))?.is_none() {
                outcome.skipped.push((request.id, "找不到影片".into()));
                continue;
            }
            let provenance = self.get_field_provenance(request.id, metadata_merge::field_tags)?;
            if provenance.is_some_and(|p| p.locked) {
                outcome.skipped.push((request.id, "使用者已鎖定標籤".into()));
                continue;
            }
            for name in &request.tags {
                let key = collection_compare_key(name);
                let (tag_id, created) = match known.get(&key) {
                    Some(id) => (*id, false),
                    None => {
                        let id = self.get_or_create_tag(name.trim(), Some(tag_category.into()))?;
                        known.insert(key, id);
                        (id, true)
                    }
                };
                let added = self.conn.execute(
                    "INSERT OR IGNORE INTO FileTags (file_id, tag_id, confidence) VALUES (?1, ?2, 1.0)",
                    params![request.id, tag_id],
                )?;
                if added > 0 {
                    self.conn.execute(
                        "INSERT INTO AiTagItems (batch_id, file_id, tag_id, created_tag)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![batch_id, request.id, tag_id, created],
                    )?;
                    outcome.added += 1;
                }
            }
        }
        outcome.batch_id = (outcome.added > 0).then_some(batch_id);
        Ok(outcome)
    }

    pub fn list_ai_tag_batches(&self) -> SqliteResult<Vec<AiTagBatch>> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.created_at, COUNT(DISTINCT i.file_id), json_group_array(DISTINCT t.name)
             FROM AiTagBatches b
             INNER JOIN AiTagItems i ON i.batch_id = b.id
             INNER JOIN Tags t ON t.id = i.tag_id
             GROUP BY b.id ORDER BY b.id DESC LIMIT 50",
        )?;
        let rows = stmt.query_map([], |row| {
            let names: String = row.get(3)?;
            Ok(AiTagBatch {
                id: row.get(0)?,
                created_at: row.get(1)?,
                file_count: row.get::<_, i64>(2)? as usize,
                tag_names: serde_json::from_str(&names).unwrap_or_default(),
            })
        })?;
        rows.collect()
    }

    /// Remove every tag the batch added; returns how many were still there
    pub fn undo_ai_tag_batch(&self, batch_id: i64) -> Result<usize, String> {
        let tx = self.immediate_tx().map_err(db_error)?;
        let run = || -> SqliteResult<usize> {
            let removed = self.conn.execute(
                "DELETE FROM FileTags WHERE (file_id, tag_id) IN
                     (SELECT file_id, tag_id FROM AiTagItems WHERE batch_id = ?1)",
                params![batch_id],
            )?;
            self.conn.execute(
                "DELETE FROM Tags WHERE id IN
                     (SELECT tag_id FROM AiTagItems WHERE batch_id = ?1 AND created_tag = 1)
                   AND NOT EXISTS (SELECT 1 FROM FileTags ft WHERE ft.tag_id = Tags.id)",
                params![batch_id],
            )?;
            self.conn
                .execute("DELETE FROM AiTagBatches WHERE id = ?1", params![batch_id])?;
            Ok(removed)
        };
        let removed = run().map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(removed)
    }

    /// Tags on this file that an AI added and nobody removed since
    pub fn ai_tag_ids(&self, file_id: i64) -> SqliteResult<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT i.tag_id FROM AiTagItems i
             INNER JOIN FileTags ft ON ft.file_id = i.file_id AND ft.tag_id = i.tag_id
             WHERE i.file_id = ?1 ORDER BY i.tag_id",
        )?;
        let rows = stmt.query_map(params![file_id], |row| row.get(0))?;
        rows.collect()
    }

    /// Queue one value for the user's review; the live value never changes here
    pub fn propose_ai_value(
        &self,
        file_id: i64,
        field: &str,
        values: &[String],
    ) -> Result<(), String> {
        if self.library_path(Some(file_id)).map_err(db_error)?.is_none() {
            return Err("找不到影片".into());
        }
        let first = values.first().map(|v| v.trim().to_string()).unwrap_or_default();
        let is_actors = field == metadata_merge::field_actors;
        let proposed = if is_actors {
            let names = self
                .canonical_names(NameKind::Actor, values)
                .map_err(db_error)?;
            (!names.is_empty()).then(|| serde_json::json!(names).to_string())
        } else {
            self.canonical_scalar(field, Some(first).filter(|v| !v.is_empty()))
                .map_err(db_error)?
        };
        let proposed = proposed.ok_or("建議內容不可空白")?;
        let tx = self.immediate_tx().map_err(db_error)?;
        if self
            .pending_current_matches_live(file_id, field, Some(&proposed))
            .map_err(db_error)?
        {
            return Err("與目前內容相同".into());
        }
        let provenance = self.get_field_provenance(file_id, field).map_err(db_error)?;
        if provenance.as_ref().is_some_and(|p| p.locked) {
            return Err("使用者已鎖定此欄位".into());
        }
        let current = if is_actors {
            let names: Vec<String> = self
                .current_collection_entries(file_id, metadata_merge::actor_category)
                .map_err(db_error)?
                .into_iter()
                .map(|entry| entry.name)
                .collect();
            (!names.is_empty()).then(|| serde_json::json!(names).to_string())
        } else {
            self.current_scalar_field_value(file_id, field)
                .map_err(db_error)?
        };
        // One slot per field: replace an earlier AI proposal, never a scraper's
        let saved = self
            .conn
            .execute(
                "INSERT INTO metadata_merge_pending (
                     file_id, field, current_value, proposed_value, current_origin,
                     proposed_source, default_action, scrape_round_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, datetime('now'))
                 ON CONFLICT(file_id, field) DO UPDATE SET
                     current_value = excluded.current_value,
                     proposed_value = excluded.proposed_value,
                     current_origin = excluded.current_origin,
                     created_at = excluded.created_at
                 WHERE metadata_merge_pending.proposed_source = excluded.proposed_source",
                params![
                    file_id,
                    field,
                    current,
                    proposed,
                    provenance.map(|p| p.origin),
                    AI_SOURCE,
                    metadata_merge::default_action_keep,
                ],
            )
            .map_err(db_error)?;
        if saved == 0 {
            return Err("此欄位已有其他來源的建議等待使用者複核".into());
        }
        tx.commit().map_err(db_error)
    }

    /// Changes only when another connection (the AI interface) wrote to the database
    pub fn data_version(&self) -> SqliteResult<i64> {
        self.conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
    }

    /// Pending review fields and who proposed them
    pub fn pending_fields(&self, file_id: i64) -> SqliteResult<Vec<(String, String)>> {
        Ok(self
            .list_metadata_merge_pending(Some(file_id))?
            .into_iter()
            .map(|row| (row.field, row.proposed_source))
            .collect())
    }

    pub(crate) fn library_path(&self, file_id: Option<i64>) -> SqliteResult<Option<String>> {
        self.conn
            .query_row("SELECT path FROM Files WHERE id = ?1", params![file_id], |row| row.get(0))
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{
        BatchEditFilesMetadataRequest, CollectionEditMode, CollectionEditOp, CollectionEntry,
    };

    /// The user's edit: gives the whole list of tags
    fn edit(db: &Database, file_id: i64, tags: &[&str]) -> i64 {
        db.batch_edit_files_metadata(&BatchEditFilesMetadataRequest {
            file_ids: vec![file_id],
            tags: Some(CollectionEditOp {
                mode: CollectionEditMode::Replace,
                names: tags.iter().map(|name| name.to_string()).collect(),
            }),
            actors: None,
            studio: None,
        })
        .unwrap()
        .change_batch_id
        .unwrap()
    }

    /// Any other change, such as adopting scraped tags or undoing that
    fn replace(db: &Database, file_id: i64, tags: &[&str]) {
        let entries: Vec<CollectionEntry> = tags
            .iter()
            .map(|name| CollectionEntry { name: name.to_string(), confidence: 1.0 })
            .collect();
        db.write_collection_entries(file_id, tag_category, &entries).unwrap();
    }

    fn tags(db: &Database, file_id: i64) -> Vec<String> {
        db.get_file_tags(file_id).unwrap().into_iter().map(|t| t.name).collect()
    }

    #[test]
    fn undoing_an_ai_batch_keeps_a_tag_the_user_added_back() {
        let db = Database::new(":memory:").unwrap();
        let id = db.insert_file("/v/a.mp4", 1, None).unwrap();
        let request = TagRequest { id, tags: vec!["Beach".into(), "Sun".into()] };
        let batch = db.add_ai_tags(&[request]).unwrap().batch_id.unwrap();

        edit(&db, id, &["Beach", "Sun", "Other"]);
        assert_eq!(db.ai_tag_ids(id).unwrap().len(), 2, "untouched tags are still the AI's");

        edit(&db, id, &["Sun", "Other"]);
        edit(&db, id, &["Beach", "Sun", "Other"]);
        assert_eq!(db.ai_tag_ids(id).unwrap().len(), 1);
        assert_eq!(db.undo_ai_tag_batch(batch).unwrap(), 1);
        assert_eq!(tags(&db, id), ["Beach", "Other"]);
    }

    #[test]
    fn undoing_the_removal_of_ai_tags_keeps_them_the_ais() {
        let db = Database::new(":memory:").unwrap();
        let id = db.insert_file("/v/a.mp4", 1, None).unwrap();
        replace(&db, id, &["Mine"]);
        let request = TagRequest { id, tags: vec!["Beach".into(), "Moon".into()] };
        let batch = db.add_ai_tags(&[request]).unwrap().batch_id.unwrap();

        let removal = edit(&db, id, &["Mine"]);
        db.undo_metadata_change_batch(removal).unwrap();
        assert_eq!(db.ai_tag_ids(id).unwrap().len(), 2);
        assert_eq!(db.undo_ai_tag_batch(batch).unwrap(), 2);
        assert_eq!(tags(&db, id), ["Mine"]);
    }

    /// A tag the AI created is of no use once its batch is undone
    #[test]
    fn undoing_an_ai_batch_drops_a_new_tag_the_user_had_removed() {
        let db = Database::new(":memory:").unwrap();
        let id = db.insert_file("/v/a.mp4", 1, None).unwrap();
        let request = TagRequest { id, tags: vec!["Moon".into()] };
        let batch = db.add_ai_tags(&[request]).unwrap().batch_id.unwrap();
        edit(&db, id, &[]);
        assert_eq!(db.undo_ai_tag_batch(batch).unwrap(), 0);
        assert!(db.list_tags(Some(tag_category)).unwrap().is_empty());
    }

    #[test]
    fn a_tag_that_comes_back_with_an_undo_is_still_the_ais() {
        let db = Database::new(":memory:").unwrap();
        let id = db.insert_file("/v/a.mp4", 1, None).unwrap();
        let request = TagRequest { id, tags: vec!["Beach".into()] };
        let batch = db.add_ai_tags(&[request]).unwrap().batch_id.unwrap();
        replace(&db, id, &["Sun"]);
        replace(&db, id, &["Beach"]);
        assert_eq!(db.ai_tag_ids(id).unwrap().len(), 1);

        // Adding it by hand after it was replaced makes it the user's
        replace(&db, id, &["Sun"]);
        edit(&db, id, &["Beach", "Sun"]);
        assert!(db.ai_tag_ids(id).unwrap().is_empty());
        db.undo_ai_tag_batch(batch).unwrap();
        assert_eq!(tags(&db, id), ["Beach", "Sun"]);
    }
}
