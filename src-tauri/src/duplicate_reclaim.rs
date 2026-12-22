//! Side-by-side duplicate comparison and space reclaim.
//!
//! Files only ever go to the OS recycle bin, one user-confirmed pair at a time.
//! What the user saw (size + mtime) is re-checked right before the move.

use crate::database::{Database, FileRecord};
use crate::ffmpeg::file_mtime_unix;
use crate::file_status;
use crate::metadata_merge::{self, actor_category};
use crate::path_template::is_same_file_identity;
use crate::phash::hex_hamming_distance;
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Disk state shown to the user, sent back to prove nothing changed since
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskState {
    pub size: u64,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSide {
    pub file: FileRecord,
    pub title: Option<String>,
    pub cover_image: Option<String>,
    pub tag_count: usize,
    /// None when the file is not on disk
    pub disk: Option<DiskState>,
}

/// Two library files waiting for a duplicate decision
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatePair {
    pub distance: u32,
    pub suspect: DuplicateSide,
    pub keeper: DuplicateSide,
    pub recommended_keep_id: i64,
}

/// Removed from the library as a duplicate earlier, but still using disk space
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateLeftover {
    pub tombstone_id: i64,
    pub path: String,
    pub disk: Option<DiskState>,
    pub keeper_path: Option<String>,
    /// Why it cannot be recycled from here
    pub blocked: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateReport {
    pub pairs: Vec<DuplicatePair>,
    pub leftovers: Vec<DuplicateLeftover>,
}

fn db_error(err: rusqlite::Error) -> String {
    format!("處理重複檔失敗: {err}")
}

pub fn disk_state(path: &Path) -> Option<DiskState> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some(DiskState {
        size: meta.len(),
        mtime: file_mtime_unix(path),
    })
}

fn recommended_keep(suspect: &DuplicateSide, keeper: &DuplicateSide) -> i64 {
    let score = |side: &DuplicateSide| {
        let pixels = i64::from(side.file.width.unwrap_or(0)) * i64::from(side.file.height.unwrap_or(0));
        (side.disk.is_some(), pixels, side.disk.map_or(0, |d| d.size))
    };
    if score(suspect) > score(keeper) {
        suspect.file.id
    } else {
        keeper.file.id
    }
}

/// Fill disk state without holding the DB lock (network drives can be slow)
pub fn check_disk(report: &mut DuplicateReport) {
    for pair in &mut report.pairs {
        for side in [&mut pair.suspect, &mut pair.keeper] {
            side.disk = disk_state(Path::new(&side.file.path));
        }
        pair.recommended_keep_id = recommended_keep(&pair.suspect, &pair.keeper);
    }
    for item in &mut report.leftovers {
        item.disk = disk_state(Path::new(&item.path));
        if item.blocked.is_none() {
            item.blocked = leftover_blocker(&item.path, item.keeper_path.as_deref());
        }
    }
    report.leftovers.retain(|item| item.disk.is_some());
}

fn leftover_blocker(path: &str, keeper_path: Option<&str>) -> Option<String> {
    match keeper_path.map(Path::new) {
        None => Some("片庫中已沒有對應的保留檔".into()),
        Some(keeper) if disk_state(keeper).is_none() => Some("保留檔目前不在磁碟上".into()),
        Some(keeper) if is_same_file_identity(keeper, Path::new(path)) => {
            Some("與保留檔是同一個檔案".into())
        }
        Some(_) => None,
    }
}

/// Move one file to the recycle bin; fails instead of deleting permanently
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    ensure_local_drive(path)?;
    #[allow(unused_mut)]
    let mut ctx = trash::TrashContext::new();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        // No Finder automation prompt; errors on volumes without a Trash
        ctx.set_delete_method(DeleteMethod::NsFileManager);
    }
    ctx.delete(path)
        .map_err(|e| format!("無法移到資源回收筒，檔案未移除：{e}"))?;
    if path.exists() {
        return Err("檔案仍在原位置，未移到資源回收筒".into());
    }
    Ok(())
}

/// Network and removable drives have no recycle bin: Windows would delete for good
#[cfg(windows)]
fn ensure_local_drive(path: &Path) -> Result<(), String> {
    use std::path::{Component, Prefix};
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_FIXED: u32 = 3;
    let real = std::fs::canonicalize(path).map_err(|e| format!("無法讀取檔案位置：{e}"))?;
    if let Some(Component::Prefix(prefix)) = real.components().next() {
        if let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind() {
            let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY: root is a NUL-terminated UTF-16 string that outlives the call
            if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED {
                return Ok(());
            }
        }
    }
    Err("此磁碟沒有資源回收筒，為避免永久刪除已停止".into())
}

/// Everything that must hold right before a file goes to the recycle bin
fn verify_unchanged(path: &str, seen: DiskState) -> Result<(), String> {
    match disk_state(Path::new(path)) {
        None => Err(format!("檔案不存在或無法讀取：{path}")),
        Some(now) if now != seen => Err(format!("檔案在比對後有變動，請重新整理後再確認：{path}")),
        Some(_) => Ok(()),
    }
}

impl Database {
    /// DB half of the report; disk state comes from [`check_disk`]
    pub fn duplicate_report(&self) -> SqliteResult<DuplicateReport> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, keeper_id, distance FROM SuspectedDuplicates
             WHERE resolution = 'pending' ORDER BY file_id",
        )?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<SqliteResult<Vec<(i64, i64, u32)>>>()?;
        let mut pairs = Vec::with_capacity(rows.len());
        for (file_id, keeper_id, distance) in rows {
            pairs.push(DuplicatePair {
                distance,
                suspect: self.duplicate_side(file_id)?,
                keeper: self.duplicate_side(keeper_id)?,
                recommended_keep_id: keeper_id,
            });
        }
        let mut leftovers = Vec::new();
        for tombstone in self.list_duplicate_tombstones()? {
            leftovers.push(DuplicateLeftover {
                tombstone_id: tombstone.id,
                keeper_path: self.library_path(tombstone.keeper_id)?,
                blocked: self
                    .get_file_by_path(&tombstone.path)?
                    .map(|_| "此檔案已重新加入片庫".into()),
                path: tombstone.path,
                disk: None,
            });
        }
        Ok(DuplicateReport { pairs, leftovers })
    }

    fn library_path(&self, file_id: Option<i64>) -> SqliteResult<Option<String>> {
        self.conn
            .query_row("SELECT path FROM Files WHERE id = ?1", params![file_id], |row| row.get(0))
            .optional()
    }

    fn duplicate_side(&self, file_id: i64) -> SqliteResult<DuplicateSide> {
        let metadata = self.get_metadata(file_id)?;
        Ok(DuplicateSide {
            file: self.get_file_by_id(file_id)?,
            title: metadata.as_ref().and_then(|m| m.title.clone()),
            cover_image: metadata.and_then(|m| m.cover_image),
            tag_count: self.get_file_tags(file_id)?.len(),
            disk: None,
        })
    }

    /// Keep one file of a pending pair, fold the other's data into it and recycle the other.
    ///
    /// `trash` runs last inside the transaction, so a failed move changes nothing.
    pub fn reclaim_duplicate(
        &self,
        keep_id: i64,
        keep_seen: DiskState,
        remove_id: i64,
        remove_seen: DiskState,
        trash: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let is_pair: bool = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM SuspectedDuplicates WHERE resolution = 'pending'
                   AND ((file_id = ?1 AND keeper_id = ?2) OR (file_id = ?2 AND keeper_id = ?1)))",
                params![keep_id, remove_id],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        if !is_pair {
            return Err("這組重複已處理過，請重新整理".into());
        }
        let keep = self.get_file_by_id(keep_id).map_err(db_error)?;
        let remove = self.get_file_by_id(remove_id).map_err(db_error)?;
        for file in [&keep, &remove] {
            let moving = self.get_pending_move_to(file.id).map_err(db_error)?;
            if file.status == file_status::processing || moving.is_some() {
                return Err(format!("檔案正在處理中，請稍後再試：{}", file.path));
            }
        }
        verify_unchanged(&keep.path, keep_seen)?;
        verify_unchanged(&remove.path, remove_seen)?;
        let remove_path = Path::new(&remove.path);
        if is_same_file_identity(Path::new(&keep.path), remove_path) {
            return Err("兩個路徑其實是同一個檔案，不能移除".into());
        }

        let tx = self.conn.unchecked_transaction().map_err(db_error)?;
        self.fold_into_kept(&keep, &remove).map_err(db_error)?;
        trash(remove_path)?;
        tx.commit()
            .map_err(|e| format!("檔案已移到資源回收筒，但資料庫更新失敗: {e}"))
    }

    fn fold_into_kept(&self, keep: &FileRecord, remove: &FileRecord) -> SqliteResult<()> {
        self.merge_personal_data(keep.id, remove.id)?;
        // Other suspects of the removed file now compare against the kept one
        let mut stmt = self.conn.prepare(
            "SELECT s.file_id, f.phash FROM SuspectedDuplicates s
             INNER JOIN Files f ON f.id = s.file_id
             WHERE s.keeper_id = ?1 AND s.file_id != ?2 AND s.resolution = 'pending'",
        )?;
        let others = stmt
            .query_map(params![remove.id, keep.id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<SqliteResult<Vec<(i64, Option<String>)>>>()?;
        for (other, phash) in others {
            let distance = keep
                .phash
                .as_deref()
                .zip(phash.as_deref())
                .and_then(|(a, b)| hex_hamming_distance(a, b));
            if let Some(distance) = distance {
                self.conn.execute(
                    "UPDATE SuspectedDuplicates SET keeper_id = ?1, distance = ?2 WHERE file_id = ?3",
                    params![keep.id, distance, other],
                )?;
            }
        }
        self.conn.execute(
            "UPDATE DuplicateTombstones SET keeper_id = ?1 WHERE keeper_id = ?2",
            params![keep.id, remove.id],
        )?;
        // Restoring it from the recycle bin must not silently re-import it
        self.insert_duplicate_tombstone(
            &remove.path,
            remove.size,
            remove.phash.as_deref(),
            Some(keep.id),
        )?;
        // Also returns the kept file to `ready` when it was the suspect
        self.delete_file_record_inner(remove.id)
    }

    /// Kept values win; blanks are filled, plays added up, tags united
    fn merge_personal_data(&self, keep_id: i64, remove_id: i64) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Files SET
                 rating = COALESCE(rating, (SELECT rating FROM Files WHERE id = ?2)),
                 play_count = play_count + (SELECT play_count FROM Files WHERE id = ?2),
                 last_played_at = NULLIF(MAX(
                     IFNULL(last_played_at, ''),
                     IFNULL((SELECT last_played_at FROM Files WHERE id = ?2), '')), '')
             WHERE id = ?1",
            params![keep_id, remove_id],
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO FileTags (file_id, tag_id, confidence)
             SELECT ?1, ft.tag_id, ft.confidence FROM FileTags ft
             INNER JOIN Tags t ON t.id = ft.tag_id
             WHERE ft.file_id = ?2 AND IFNULL(t.category, '') != ?3",
            params![keep_id, remove_id, actor_category],
        )?;
        let locked = |field: &str| -> SqliteResult<bool> {
            self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM field_provenance
                 WHERE file_id = ?1 AND field = ?2 AND locked = 1)",
                params![keep_id, field],
                |row| row.get(0),
            )
        };
        let copy_origin = |field: &str| {
            self.conn.execute(
                "INSERT OR REPLACE INTO field_provenance (file_id, field, origin, locked, updated_at)
                 SELECT ?1, field, origin, locked, updated_at FROM field_provenance
                 WHERE file_id = ?2 AND field = ?3",
                params![keep_id, remove_id, field],
            )
        };
        let actors = self.current_collection_entries(remove_id, actor_category)?;
        if !actors.is_empty()
            && self.current_collection_entries(keep_id, actor_category)?.is_empty()
            && !locked(metadata_merge::field_actors)?
        {
            self.write_collection_entries(keep_id, actor_category, &actors)?;
            copy_origin(metadata_merge::field_actors)?;
        }
        if self.has_metadata_row(remove_id)? {
            self.conn.execute(
                "INSERT OR IGNORE INTO Metadata (file_id) VALUES (?1)",
                params![keep_id],
            )?;
            for field in [
                metadata_merge::field_title,
                metadata_merge::field_studio,
                metadata_merge::field_release_date,
                metadata_merge::field_summary,
                metadata_merge::field_cover_image,
                "source_type",
            ] {
                if locked(field)? {
                    continue;
                }
                // `field` is one of the column names listed above, never user input
                let filled = self.conn.execute(
                    &format!(
                        "UPDATE Metadata SET {field} =
                             (SELECT {field} FROM Metadata WHERE file_id = ?2)
                         WHERE file_id = ?1 AND TRIM(IFNULL({field}, '')) = ''
                           AND EXISTS (SELECT 1 FROM Metadata
                               WHERE file_id = ?2 AND TRIM(IFNULL({field}, '')) != '')"
                    ),
                    params![keep_id, remove_id],
                )?;
                if filled > 0 {
                    copy_origin(field)?;
                }
            }
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO ScrapeSourceIds (file_id, source, remote_id, updated_at)
             SELECT ?1, source, remote_id, updated_at FROM ScrapeSourceIds WHERE file_id = ?2",
            params![keep_id, remove_id],
        )?;
        Ok(())
    }

    /// Recycle a file that already left the library as a duplicate
    pub fn reclaim_leftover(
        &self,
        tombstone_id: i64,
        seen: DiskState,
        trash: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let tombstone = self
            .list_duplicate_tombstones()
            .map_err(db_error)?
            .into_iter()
            .find(|t| t.id == tombstone_id)
            .ok_or("此紀錄已不存在，請重新整理")?;
        if self.get_file_by_path(&tombstone.path).map_err(db_error)?.is_some() {
            return Err("此檔案已重新加入片庫".into());
        }
        // Same path, different content: this is no longer the confirmed duplicate
        if tombstone.size.is_some_and(|size| size != seen.size as i64) {
            return Err("檔案大小與當初確認的重複檔不同，已停止".into());
        }
        let keeper = self.library_path(tombstone.keeper_id).map_err(db_error)?;
        if let Some(reason) = leftover_blocker(&tombstone.path, keeper.as_deref()) {
            return Err(reason);
        }
        verify_unchanged(&tombstone.path, seen)?;
        trash(Path::new(&tombstone.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Metadata;
    use std::fs;
    use tempfile::TempDir;

    struct Pair {
        db: Database,
        dir: TempDir,
        suspect: i64,
        keeper: i64,
    }

    impl Pair {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let db = Database::new(":memory:").unwrap();
            let add = |name: &str, bytes: usize| {
                let path = dir.path().join(name);
                fs::write(&path, vec![0u8; bytes]).unwrap();
                let hash = Some("00000000000000ff".to_string());
                db.insert_file(path.to_str().unwrap(), bytes as u64, hash).unwrap()
            };
            let keeper = add("keeper.mp4", 10);
            let suspect = add("suspect.mp4", 20);
            db.mark_suspected_duplicate_atomic(suspect, keeper, 2, None).unwrap();
            Pair { db, dir, suspect, keeper }
        }

        fn seen(&self, id: i64) -> DiskState {
            disk_state(Path::new(&self.db.get_file_by_id(id).unwrap().path)).unwrap()
        }

        fn reclaim(
            &self,
            keep: i64,
            remove: i64,
            trash: impl FnOnce(&Path) -> Result<(), String>,
        ) -> Result<(), String> {
            self.db
                .reclaim_duplicate(keep, self.seen(keep), remove, self.seen(remove), trash)
        }

        fn metadata(&self, file_id: i64, title: Option<&str>, studio: &str) {
            self.db
                .update_metadata(&Metadata {
                    file_id,
                    title: title.map(str::to_string),
                    studio: Some(studio.into()),
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    sprite_sheet_path: None,
                    source_type: None,
                })
                .unwrap();
        }
    }

    fn fake_trash(path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|e| e.to_string())
    }

    #[test]
    fn keeping_the_suspect_merges_data_and_recycles_the_old_keeper() {
        let p = Pair::new();
        let db = &p.db;
        db.set_file_rating(p.keeper, Some(5)).unwrap();
        db.record_file_play(p.keeper).unwrap();
        db.record_file_play(p.suspect).unwrap();
        let tag = db.get_or_create_tag("best", Some("Tag".into())).unwrap();
        db.add_file_tag(p.keeper, tag, 1.0).unwrap();
        p.metadata(p.keeper, Some("Old title"), "Old studio");
        p.metadata(p.suspect, None, "Kept studio");
        let other = db
            .insert_file("/v/other.mp4", 1, Some("00000000000000f0".into()))
            .unwrap();
        db.mark_suspected_duplicate_atomic(other, p.keeper, 1, None).unwrap();

        let mut report = db.duplicate_report().unwrap();
        check_disk(&mut report);
        assert_eq!(report.pairs[0].recommended_keep_id, p.suspect, "bigger file wins");

        let old_path = db.get_file_by_id(p.keeper).unwrap().path;
        p.reclaim(p.suspect, p.keeper, fake_trash).unwrap();
        let kept = db.get_file_by_id(p.suspect).unwrap();
        assert_eq!(kept.status, file_status::ready);
        assert_eq!((kept.rating, kept.play_count), (Some(5), 2));
        assert!(kept.last_played_at.is_some());
        assert!(db.get_file_tags(p.suspect).unwrap().iter().any(|t| t.name == "best"));
        let meta = db.get_metadata(p.suspect).unwrap().unwrap();
        assert_eq!(meta.title.as_deref(), Some("Old title"));
        assert_eq!(meta.studio.as_deref(), Some("Kept studio"));
        assert!(db.get_file_by_id(p.keeper).is_err());
        assert!(!Path::new(&old_path).exists());
        let moved = db.get_pending_suspected_duplicate(other).unwrap().unwrap();
        assert_eq!((moved.keeper_id, moved.distance), (p.suspect, 4));
        assert!(p.db.duplicate_report().unwrap().leftovers.iter().any(|l| l.path == old_path));
    }

    #[test]
    fn failed_trash_or_changed_file_leaves_everything_untouched() {
        let p = Pair::new();
        let err = p.reclaim(p.keeper, p.suspect, |_| Err("no bin".into())).unwrap_err();
        assert_eq!(err, "no bin");
        assert!(p.db.get_pending_suspected_duplicate(p.suspect).unwrap().is_some());
        assert!(p.db.list_duplicate_tombstones().unwrap().is_empty());

        let (keep, remove) = (p.seen(p.keeper), p.seen(p.suspect));
        let never = |_: &Path| -> Result<(), String> { panic!("must not reach the recycle bin") };
        fs::write(p.dir.path().join("suspect.mp4"), b"rewritten").unwrap();
        assert!(p.db.reclaim_duplicate(p.keeper, keep, p.suspect, remove, never).is_err());
        let remove = p.seen(p.suspect);
        fs::remove_file(p.dir.path().join("keeper.mp4")).unwrap();
        assert!(p.db.reclaim_duplicate(p.keeper, keep, p.suspect, remove, never).is_err());
        assert!(p.db.get_file_by_id(p.suspect).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_two_paths_to_one_file() {
        let p = Pair::new();
        let suspect = p.dir.path().join("suspect.mp4");
        fs::remove_file(&suspect).unwrap();
        fs::hard_link(p.dir.path().join("keeper.mp4"), &suspect).unwrap();
        assert!(p.reclaim(p.keeper, p.suspect, |_| panic!("same file")).is_err());
    }

    /// Puts a tiny file in the real recycle bin, so only on request:
    /// `cargo test --features test-support --lib real_recycle_bin -- --ignored`
    #[test]
    #[ignore]
    fn real_recycle_bin_takes_the_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idam-recycle-bin-test.txt");
        fs::write(&path, b"safe to delete").unwrap();
        move_to_trash(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn leftover_needs_an_existing_keeper_and_the_same_size() {
        let p = Pair::new();
        p.db.confirm_suspected_duplicate(p.suspect).unwrap();
        let mut report = p.db.duplicate_report().unwrap();
        check_disk(&mut report);
        let item = report.leftovers.remove(0);
        assert!(item.blocked.is_none());
        let seen = item.disk.unwrap();

        let keeper = p.dir.path().join("keeper.mp4");
        fs::rename(&keeper, p.dir.path().join("away.mp4")).unwrap();
        assert!(p.db.reclaim_leftover(item.tombstone_id, seen, |_| panic!()).is_err());
        fs::rename(p.dir.path().join("away.mp4"), &keeper).unwrap();

        fs::write(&item.path, b"new content").unwrap();
        let now = disk_state(Path::new(&item.path)).unwrap();
        assert!(p.db.reclaim_leftover(item.tombstone_id, now, |_| panic!()).is_err());
        fs::write(&item.path, vec![0u8; 20]).unwrap();
        let now = disk_state(Path::new(&item.path)).unwrap();
        p.db.reclaim_leftover(item.tombstone_id, now, fake_trash).unwrap();
        assert!(!Path::new(&item.path).exists());
    }
}
