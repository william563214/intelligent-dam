//! Actor / studio alias merge: rename history to one canonical name and keep
//! mapping old spellings on every later write. Never moves or renames files.

use crate::database::{CollectionEntry, Database, LibraryQuery};
use crate::metadata_merge::{self, actor_category, collection_compare_key};
use crate::studio_fold::studio_segment_compare_key;
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameKind {
    Actor,
    Studio,
}

impl NameKind {
    fn as_str(self) -> &'static str {
        match self {
            NameKind::Actor => "actor",
            NameKind::Studio => "studio",
        }
    }

    fn key(self, name: &str) -> String {
        match self {
            NameKind::Actor => collection_compare_key(name),
            NameKind::Studio => studio_segment_compare_key(name),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AliasRow {
    key: String,
    alias: String,
    canonical: String,
}

/// What a merge changed; undo only touches values that still match `new`
#[derive(Debug, Default, Serialize, Deserialize)]
struct UndoLog {
    aliases: Vec<AliasRow>,
    tags: Vec<(i64, String)>,
    files: Vec<Change>,
    lists: Vec<Change>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Change {
    id: i64,
    old: String,
    new: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NameMerge {
    pub id: i64,
    pub kind: NameKind,
    pub canonical: String,
    /// Names folded into `canonical`
    pub merged_names: Vec<String>,
    pub affected_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NameMergeUndo {
    pub restored_files: usize,
    /// Edited after the merge, so left as they are
    pub skipped_files: usize,
}

fn db_error(err: rusqlite::Error) -> String {
    format!("別名合併失敗: {err}")
}

fn json_error(err: serde_json::Error) -> String {
    format!("別名合併紀錄無法處理: {err}")
}

impl Database {
    pub(crate) fn install_name_aliases_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS NameAliases (
                kind TEXT NOT NULL CHECK (kind IN ('actor', 'studio')),
                alias_key TEXT NOT NULL,
                alias TEXT NOT NULL,
                canonical TEXT NOT NULL,
                PRIMARY KEY (kind, alias_key)
            );
            CREATE TABLE IF NOT EXISTS NameMerges (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK (kind IN ('actor', 'studio')),
                canonical TEXT NOT NULL,
                merged_json TEXT NOT NULL,
                affected_files INTEGER NOT NULL,
                undo_json TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'applied' CHECK (status IN ('applied', 'undone')),
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );",
        )
    }

    /// Canonical spelling for a name, or the trimmed name when it has no alias
    pub fn canonical_name(&self, kind: NameKind, name: &str) -> SqliteResult<String> {
        let name = name.trim();
        let found: Option<String> = self
            .conn
            .prepare_cached("SELECT canonical FROM NameAliases WHERE kind = ?1 AND alias_key = ?2")?
            .query_row(params![kind.as_str(), kind.key(name)], |row| row.get(0))
            .optional()?;
        Ok(found.unwrap_or_else(|| name.to_string()))
    }

    /// Canonical names in order, one per person
    pub fn canonical_names(&self, kind: NameKind, names: &[String]) -> SqliteResult<Vec<String>> {
        let names = names
            .iter()
            .map(|name| self.canonical_name(kind, name))
            .collect::<SqliteResult<Vec<_>>>()?;
        Ok(metadata_merge::dedupe_preserve_order(&names))
    }

    /// Canonical value for a stored scalar field (only studio has aliases)
    pub(crate) fn canonical_scalar(
        &self,
        field: &str,
        value: Option<String>,
    ) -> SqliteResult<Option<String>> {
        match value {
            Some(v) if field == metadata_merge::field_studio => {
                self.canonical_name(NameKind::Studio, &v).map(Some)
            }
            other => Ok(other),
        }
    }

    /// canonical compare key -> old spellings, for display and search
    pub(crate) fn aliases_by_canonical(
        &self,
        kind: NameKind,
    ) -> SqliteResult<BTreeMap<String, Vec<String>>> {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in self.alias_rows(kind)? {
            if row.alias != row.canonical {
                map.entry(kind.key(&row.canonical)).or_default().push(row.alias);
            }
        }
        Ok(map)
    }

    fn alias_rows(&self, kind: NameKind) -> SqliteResult<Vec<AliasRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT alias_key, alias, canonical FROM NameAliases WHERE kind = ?1 ORDER BY alias",
        )?;
        let rows = stmt.query_map(params![kind.as_str()], |row| {
            Ok(AliasRow {
                key: row.get(0)?,
                alias: row.get(1)?,
                canonical: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    fn put_alias(&self, kind: NameKind, row: &AliasRow) -> SqliteResult<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO NameAliases (kind, alias_key, alias, canonical)
             VALUES (?1, ?2, ?3, ?4)",
            params![kind.as_str(), row.key, row.alias, row.canonical],
        )?;
        Ok(())
    }

    /// Same work as [`Self::merge_names`] rolled back, so the counts are exact
    pub fn preview_name_merge(
        &self,
        kind: NameKind,
        names: &[String],
        canonical: &str,
    ) -> Result<NameMerge, String> {
        let _rolled_back_on_drop = self.conn.unchecked_transaction().map_err(db_error)?;
        self.merge_names_in_tx(kind, names, canonical)
    }

    pub fn merge_names(
        &self,
        kind: NameKind,
        names: &[String],
        canonical: &str,
    ) -> Result<NameMerge, String> {
        let tx = self.conn.unchecked_transaction().map_err(db_error)?;
        let merge = self.merge_names_in_tx(kind, names, canonical)?;
        tx.commit().map_err(db_error)?;
        Ok(merge)
    }

    fn merge_names_in_tx(
        &self,
        kind: NameKind,
        names: &[String],
        canonical: &str,
    ) -> Result<NameMerge, String> {
        let canonical = canonical.trim();
        let canonical_key = kind.key(canonical);
        if canonical_key.is_empty() {
            return Err("主要名稱不可空白".into());
        }
        let mut keys = HashSet::from([canonical_key.clone()]);
        let mut merged_names = Vec::new();
        for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            if keys.insert(kind.key(name)) {
                merged_names.push(name.to_string());
            }
        }
        if merged_names.is_empty() {
            return Err("請至少選擇兩個不同的名稱".into());
        }

        let mut undo = UndoLog {
            aliases: self.alias_rows(kind).map_err(db_error)?,
            ..Default::default()
        };
        // Older aliases of a merged name follow it to the new canonical
        for row in &undo.aliases {
            if keys.contains(&kind.key(&row.canonical)) {
                keys.insert(row.key.clone());
                let row = AliasRow {
                    canonical: canonical.to_string(),
                    ..row.clone()
                };
                self.put_alias(kind, &row).map_err(db_error)?;
            }
        }
        for name in merged_names.iter().map(String::as_str).chain([canonical]) {
            let row = AliasRow {
                key: kind.key(name),
                alias: name.to_string(),
                canonical: canonical.to_string(),
            };
            self.put_alias(kind, &row).map_err(db_error)?;
        }

        let tag_map = match kind {
            NameKind::Actor => self.rename_actors(&keys, canonical, &mut undo),
            NameKind::Studio => self.rename_studios(&keys, canonical, &mut undo).map(|()| None),
        }
        .map_err(db_error)?;
        self.remap_smart_lists(kind, &keys, canonical, tag_map, &mut undo)?;
        self.drop_settled_pending(kind, &undo.files).map_err(db_error)?;

        self.conn
            .execute(
                "INSERT INTO NameMerges (kind, canonical, merged_json, affected_files, undo_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    kind.as_str(),
                    canonical,
                    serde_json::to_string(&merged_names).map_err(json_error)?,
                    undo.files.len() as i64,
                    serde_json::to_string(&undo).map_err(json_error)?,
                ],
            )
            .map_err(db_error)?;
        Ok(NameMerge {
            id: self.conn.last_insert_rowid(),
            kind,
            canonical: canonical.to_string(),
            merged_names,
            affected_files: undo.files.len(),
        })
    }

    /// Returns (removed tag ids, canonical tag id) when any tag row was folded
    fn rename_actors(
        &self,
        keys: &HashSet<String>,
        canonical: &str,
        undo: &mut UndoLog,
    ) -> SqliteResult<Option<(HashSet<i64>, i64)>> {
        for tag in self.list_tags(Some(actor_category))? {
            if tag.name != canonical && keys.contains(&NameKind::Actor.key(&tag.name)) {
                undo.tags.push((tag.id, tag.name));
            }
        }
        if undo.tags.is_empty() {
            return Ok(None);
        }
        let mut files = HashSet::new();
        for (tag_id, _) in &undo.tags {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT file_id FROM FileTags WHERE tag_id = ?1")?;
            for id in stmt.query_map(params![tag_id], |row| row.get::<_, i64>(0))? {
                files.insert(id?);
            }
        }
        for id in files {
            let old = self.current_collection_entries(id, actor_category)?;
            // Writing maps every name through the aliases stored above
            self.write_collection_entries(id, actor_category, &old)?;
            let new = self.current_collection_entries(id, actor_category)?;
            undo.files.push(Change {
                id,
                old: Self::serialize_collection_entries(&old),
                new: Self::serialize_collection_entries(&new),
            });
        }
        for (tag_id, _) in &undo.tags {
            self.conn
                .execute("DELETE FROM Tags WHERE id = ?1", params![tag_id])?;
        }
        let canonical_id = self.get_or_create_tag(canonical, Some(actor_category.into()))?;
        let removed = undo.tags.iter().map(|(id, _)| *id).collect();
        Ok(Some((removed, canonical_id)))
    }

    fn rename_studios(
        &self,
        keys: &HashSet<String>,
        canonical: &str,
        undo: &mut UndoLog,
    ) -> SqliteResult<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_id, studio FROM Metadata WHERE TRIM(IFNULL(studio, '')) != ''")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            .collect::<SqliteResult<Vec<_>>>()?;
        for (id, old) in rows {
            if old != canonical && keys.contains(&NameKind::Studio.key(&old)) {
                self.set_studio(id, canonical)?;
                undo.files.push(Change {
                    id,
                    old,
                    new: canonical.to_string(),
                });
            }
        }
        Ok(())
    }

    fn set_studio(&self, file_id: i64, studio: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Metadata SET studio = ?2 WHERE file_id = ?1",
            params![file_id, studio],
        )?;
        Ok(())
    }

    fn remap_smart_lists(
        &self,
        kind: NameKind,
        keys: &HashSet<String>,
        canonical: &str,
        tag_map: Option<(HashSet<i64>, i64)>,
        undo: &mut UndoLog,
    ) -> Result<(), String> {
        for list in self.list_smart_lists().map_err(db_error)? {
            let mut query: LibraryQuery = list.query.clone();
            match (kind, &tag_map) {
                (NameKind::Actor, Some((removed, canonical_id))) => {
                    let mut seen = HashSet::new();
                    query.tag_ids = query
                        .tag_ids
                        .iter()
                        .map(|id| if removed.contains(id) { *canonical_id } else { *id })
                        .filter(|id| seen.insert(*id))
                        .collect();
                }
                (NameKind::Studio, _) => {
                    if query.studio.as_ref().is_some_and(|s| keys.contains(&kind.key(s))) {
                        query.studio = Some(canonical.to_string());
                    }
                }
                _ => {}
            }
            let old = serde_json::to_string(&list.query).map_err(json_error)?;
            let new = serde_json::to_string(&query).map_err(json_error)?;
            if old != new {
                self.update_smart_list(list.id, None, Some(&query))?;
                undo.lists.push(Change { id: list.id, old, new });
            }
        }
        Ok(())
    }

    /// Drop review rows whose proposal is now the same name as the live value
    fn drop_settled_pending(&self, kind: NameKind, files: &[Change]) -> SqliteResult<()> {
        let field = match kind {
            NameKind::Actor => metadata_merge::field_actors,
            NameKind::Studio => metadata_merge::field_studio,
        };
        for file in files {
            let proposed: Option<Option<String>> = self
                .conn
                .query_row(
                    "SELECT proposed_value FROM metadata_merge_pending
                     WHERE file_id = ?1 AND field = ?2",
                    params![file.id, field],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(proposed) = proposed {
                if self.pending_current_matches_live(file.id, field, proposed.as_deref())? {
                    self.conn.execute(
                        "DELETE FROM metadata_merge_pending WHERE file_id = ?1 AND field = ?2",
                        params![file.id, field],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Latest merge of this kind that can still be undone
    pub fn last_name_merge(&self, kind: NameKind) -> SqliteResult<Option<NameMerge>> {
        self.conn
            .query_row(
                "SELECT id, canonical, merged_json, affected_files FROM NameMerges
                 WHERE kind = ?1 AND status = 'applied' ORDER BY id DESC LIMIT 1",
                params![kind.as_str()],
                |row| {
                    let merged: String = row.get(2)?;
                    Ok(NameMerge {
                        id: row.get(0)?,
                        kind,
                        canonical: row.get(1)?,
                        merged_names: serde_json::from_str(&merged).unwrap_or_default(),
                        affected_files: row.get::<_, i64>(3)? as usize,
                    })
                },
            )
            .optional()
    }

    /// Undo newest first so alias chains unwind in order
    pub fn undo_name_merge(&self, kind: NameKind, id: i64) -> Result<NameMergeUndo, String> {
        let tx = self.conn.unchecked_transaction().map_err(db_error)?;
        if self.last_name_merge(kind).map_err(db_error)?.map(|m| m.id) != Some(id) {
            return Err("只能還原最近一次合併".into());
        }
        let raw: String = self
            .conn
            .query_row("SELECT undo_json FROM NameMerges WHERE id = ?1", params![id], |row| {
                row.get(0)
            })
            .map_err(db_error)?;
        let undo: UndoLog = serde_json::from_str(&raw).map_err(json_error)?;
        let result = self.apply_undo(kind, id, &undo).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(result)
    }

    fn apply_undo(&self, kind: NameKind, id: i64, undo: &UndoLog) -> SqliteResult<NameMergeUndo> {
        // Aliases first: restoring old names must not map them forward again
        self.conn
            .execute("DELETE FROM NameAliases WHERE kind = ?1", params![kind.as_str()])?;
        for row in &undo.aliases {
            self.put_alias(kind, row)?;
        }
        // Same ids as before, so restored smart lists point at them again
        for (tag_id, name) in &undo.tags {
            self.conn.execute(
                "INSERT OR IGNORE INTO Tags (id, name, category) VALUES (?1, ?2, ?3)",
                params![tag_id, name, actor_category],
            )?;
        }
        let mut restored_files = 0;
        for file in &undo.files {
            if self.restore_file(kind, file)? {
                restored_files += 1;
            }
        }
        for list in &undo.lists {
            self.conn.execute(
                "UPDATE SmartLists SET query_json = ?2 WHERE id = ?1 AND query_json = ?3",
                params![list.id, list.old, list.new],
            )?;
        }
        self.conn
            .execute("UPDATE NameMerges SET status = 'undone' WHERE id = ?1", params![id])?;
        Ok(NameMergeUndo {
            restored_files,
            skipped_files: undo.files.len() - restored_files,
        })
    }

    fn restore_file(&self, kind: NameKind, file: &Change) -> SqliteResult<bool> {
        match kind {
            NameKind::Actor => {
                let entries = |raw: &str| -> SqliteResult<Vec<CollectionEntry>> {
                    Self::parse_collection_entries(Some(raw))
                };
                let live = self.current_collection_entries(file.id, actor_category)?;
                if live != entries(&file.new)? {
                    return Ok(false);
                }
                self.write_collection_entries(file.id, actor_category, &entries(&file.old)?)?;
            }
            NameKind::Studio => {
                let live = self.get_metadata(file.id)?.and_then(|m| m.studio);
                if live.as_deref() != Some(file.new.as_str()) {
                    return Ok(false);
                }
                self.set_studio(file.id, &file.old)?;
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{CategoryListQuery, Metadata, ScrapeMergePersistRequest};
    use crate::metadata_merge::ScrapeMergeInput;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn add(db: &Database, path: &str, studio: &str, actors: &[&str]) -> i64 {
        let id = db.insert_file(path, 1, None).unwrap();
        scrape(db, id, studio, actors);
        id
    }

    fn scrape(db: &Database, id: i64, studio: &str, actors: &[&str]) -> usize {
        db.plan_and_persist_scrape_merge(ScrapeMergePersistRequest {
            file_id: id,
            scraped: ScrapeMergeInput {
                title: Some("T".into()),
                studio: Some(studio.into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: names(actors),
                proposed_source: "test".into(),
                source_type: "scraped".into(),
                existing_sprite: None,
            },
            source_remote: None,
            scrape_round_id: "r",
            status: "ready",
        })
        .unwrap()
        .pending_count
    }

    fn actors(db: &Database, id: i64) -> Vec<String> {
        db.current_collection_entries(id, actor_category)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    fn studio(db: &Database, id: i64) -> Option<String> {
        db.get_metadata(id).unwrap().and_then(|m: Metadata| m.studio)
    }

    fn search(db: &Database, needle: &str) -> Vec<i64> {
        let mut ids = db
            .list_filtered_file_ids(&LibraryQuery {
                title_contains: Some(needle.into()),
                ..Default::default()
            })
            .unwrap();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn actor_merge_rewrites_history_lists_and_later_scrapes_then_undoes() {
        let db = Database::new(":memory:").unwrap();
        let a = add(&db, "/v/1.mp4", "S", &["三上悠亜"]);
        let b = add(&db, "/v/2.mp4", "S", &["Yua Mikami", "Other"]);
        let both = add(&db, "/v/3.mp4", "S", &["三上悠亜", "Yua Mikami"]);
        let old_tag = db.get_or_create_tag("Yua Mikami", Some("Actor".into())).unwrap();
        let list = db
            .create_smart_list(
                "yua",
                &LibraryQuery { tag_ids: vec![old_tag], ..Default::default() },
                "user",
            )
            .unwrap();

        let picked = names(&["三上悠亜", "Yua Mikami"]);
        let preview = db.preview_name_merge(NameKind::Actor, &picked, "三上悠亜").unwrap();
        assert_eq!(preview.affected_files, 2);
        assert_eq!(actors(&db, b), names(&["Other", "Yua Mikami"]), "preview must not write");

        let merge = db.merge_names(NameKind::Actor, &picked, "三上悠亜").unwrap();
        assert_eq!(merge.affected_files, 2);
        assert_eq!(actors(&db, both), names(&["三上悠亜"]));
        let query = db.get_smart_list(list.id).unwrap().unwrap().query;
        assert_eq!(db.list_filtered_file_ids(&query).unwrap().len(), 3);
        assert_eq!(search(&db, "Mikami"), vec![a, b, both]);
        let cats = db
            .list_actor_categories(&CategoryListQuery {
                name_contains: Some("mikami".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].aliases, names(&["Yua Mikami"]));

        let later = add(&db, "/v/4.mp4", "S", &["ＹＵＡ mikami"]);
        assert_eq!(actors(&db, later), names(&["三上悠亜"]));
        assert_eq!(scrape(&db, a, "S", &["Yua Mikami"]), 0, "alias is not a conflict");

        let undone = db.undo_name_merge(NameKind::Actor, merge.id).unwrap();
        assert_eq!((undone.restored_files, undone.skipped_files), (2, 0));
        assert_eq!(actors(&db, b), names(&["Other", "Yua Mikami"]));
        assert_eq!(actors(&db, both).len(), 2);
        let query = db.get_smart_list(list.id).unwrap().unwrap().query;
        assert_eq!(query.tag_ids, vec![old_tag]);
        assert_eq!(db.list_filtered_file_ids(&query).unwrap().len(), 2);
    }

    #[test]
    fn studio_merge_chains_filters_by_old_name_and_undoes_newest_first() {
        let db = Database::new(":memory:").unwrap();
        let a = add(&db, "/v/1.mp4", "S1", &[]);
        let b = add(&db, "/v/2.mp4", "S1 No.1 Style", &[]);
        let c = add(&db, "/v/3.mp4", "エスワン", &[]);
        let first = db
            .merge_names(NameKind::Studio, &names(&["S1 No.1 Style"]), "S1")
            .unwrap();
        let second = db.merge_names(NameKind::Studio, &names(&["S1"]), "エスワン").unwrap();
        for id in [a, b, c] {
            assert_eq!(studio(&db, id).as_deref(), Some("エスワン"));
        }
        let by_old = LibraryQuery {
            studio: Some("s1 no.1 style".into()),
            ..Default::default()
        };
        assert_eq!(db.list_filtered_file_ids(&by_old).unwrap().len(), 3);

        assert!(db.undo_name_merge(NameKind::Studio, first.id).is_err());
        // A later manual edit is kept
        db.set_studio(b, "Manual").unwrap();
        let undone = db.undo_name_merge(NameKind::Studio, second.id).unwrap();
        assert_eq!((undone.restored_files, undone.skipped_files), (1, 1));
        assert_eq!(studio(&db, a).as_deref(), Some("S1"));
        assert_eq!(studio(&db, b).as_deref(), Some("Manual"));
        assert_eq!(db.canonical_name(NameKind::Studio, "S1 No.1 Style").unwrap(), "S1");
        db.undo_name_merge(NameKind::Studio, first.id).unwrap();
        assert_eq!(
            db.canonical_name(NameKind::Studio, "S1 No.1 Style").unwrap(),
            "S1 No.1 Style"
        );
    }

    #[test]
    fn earlier_scrape_can_still_be_undone_after_a_merge() {
        let db = Database::new(":memory:").unwrap();
        let id = add(&db, "/v/1.mp4", "Old", &["Alias"]);
        let batch = db.latest_undoable_metadata_change_batch().unwrap().unwrap();
        db.merge_names(NameKind::Studio, &names(&["Old"]), "New").unwrap();
        db.merge_names(NameKind::Actor, &names(&["Alias"]), "Main").unwrap();
        db.undo_metadata_change_batch(batch.id).unwrap();
        assert_eq!(studio(&db, id), None);
        assert!(actors(&db, id).is_empty());
    }

    #[test]
    fn rejects_blank_or_single_name() {
        let db = Database::new(":memory:").unwrap();
        assert!(db.merge_names(NameKind::Actor, &names(&["A"]), " ").is_err());
        assert!(db.merge_names(NameKind::Actor, &names(&["A", "ａ"]), "a").is_err());
    }
}
