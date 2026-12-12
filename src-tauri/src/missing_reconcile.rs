//! Two-phase missing-file reconciliation (#74)
//!
//! Phase 1 check is strictly read-only (no DB writes, no deletes).
//! Phase 2 cleanup marks personal-data rows as missing, optionally deletes
//! empty rows, and removes unreferenced cover/sprite/VTT cache files that
//! lie under the app cache directories.

use crate::database::{Database, FilePersonalSnapshot};
use crate::file_status;
use crate::path_template::{normalize_db_path, path_is_under, path_is_under_any};
use crate::scanner::{cover_output_dir, sprite_output_dir};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use walkdir::WalkDir;

#[allow(non_upper_case_globals)]
const orphan_kind_cover: &str = "cover";

#[allow(non_upper_case_globals)]
const orphan_kind_sprite: &str = "sprite";

#[allow(non_upper_case_globals)]
const orphan_kind_vtt: &str = "vtt";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonalDataFlags {
    pub rating: bool,
    pub tags: bool,
    pub actors: bool,
    pub studio: bool,
    pub play_stats: bool,
    pub locked_fields: bool,
}

impl PersonalDataFlags {
    pub fn from_snapshot(snap: &FilePersonalSnapshot) -> Self {
        Self {
            rating: snap.rating.is_some(),
            tags: snap.has_tags,
            actors: snap.has_actors,
            studio: snap.has_studio,
            play_stats: snap.play_count > 0 || snap.last_played_at.is_some(),
            locked_fields: snap.has_locked_fields,
        }
    }

    pub fn any(&self) -> bool {
        self.rating
            || self.tags
            || self.actors
            || self.studio
            || self.play_stats
            || self.locked_fields
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MissingFileEntry {
    pub file_id: i64,
    pub path: String,
    pub size: u64,
    pub phash: Option<String>,
    pub status: String,
    pub has_personal_data: bool,
    pub personal_data: PersonalDataFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrphanCacheEntry {
    pub path: String,
    pub kind: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct MissingReconcileSummary {
    pub missing_with_personal_data_count: usize,
    pub missing_without_personal_data_count: usize,
    pub orphan_cache_count: usize,
    pub orphan_cache_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MissingReconcileReport {
    pub missing_with_personal_data: Vec<MissingFileEntry>,
    pub missing_without_personal_data: Vec<MissingFileEntry>,
    pub orphan_cache: Vec<OrphanCacheEntry>,
    pub summary: MissingReconcileSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MissingCleanupOptions {
    /// Delete unreferenced cover / sprite / VTT files under cache dirs
    pub delete_orphan_cache: bool,
    /// Delete DB rows that have no personal data (default false for safety)
    pub delete_rows_without_personal_data: bool,
}

impl Default for MissingCleanupOptions {
    fn default() -> Self {
        Self {
            delete_orphan_cache: true,
            delete_rows_without_personal_data: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct MissingCleanupResult {
    pub marked_missing_count: usize,
    pub deleted_row_count: usize,
    pub deleted_orphan_cache_count: usize,
    pub deleted_orphan_cache_bytes: u64,
    pub skipped_personal_data_row_count: usize,
}

/// Cache roots used for orphan detection and safe deletion
pub fn cache_roots(app_data_dir: &Path) -> Vec<PathBuf> {
    vec![
        cover_output_dir(app_data_dir),
        sprite_output_dir(app_data_dir),
    ]
}

fn path_exists_on_disk(path: &str) -> bool {
    Path::new(path).exists()
}

fn classify_cache_kind(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("vtt") => orphan_kind_vtt,
        Some("jpg" | "jpeg" | "png" | "webp") => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.starts_with("cover_") {
                orphan_kind_cover
            } else {
                orphan_kind_sprite
            }
        }
        _ => orphan_kind_sprite,
    }
}

fn collect_referenced_cache_keys(db: &Database) -> Result<HashSet<String>> {
    let paths = db
        .list_metadata_cache_paths()
        .context("list metadata cache paths")?;
    let mut keys = HashSet::new();
    for (cover, sprite) in paths {
        if let Some(c) = cover {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                keys.insert(normalize_db_path(trimmed));
                // Sprite jpg often sits beside the VTT referenced in DB
                let p = PathBuf::from(trimmed);
                if let Some(stem) = p.file_stem() {
                    let jpg = p.with_file_name(format!("{}.jpg", stem.to_string_lossy()));
                    keys.insert(normalize_db_path(&jpg.to_string_lossy()));
                    let vtt = p.with_extension("vtt");
                    keys.insert(normalize_db_path(&vtt.to_string_lossy()));
                }
            }
        }
        if let Some(s) = sprite {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                keys.insert(normalize_db_path(trimmed));
                let p = PathBuf::from(trimmed);
                // VTT references companion jpg with same stem
                let jpg = p.with_extension("jpg");
                keys.insert(normalize_db_path(&jpg.to_string_lossy()));
                let vtt = p.with_extension("vtt");
                keys.insert(normalize_db_path(&vtt.to_string_lossy()));
            }
        }
    }
    Ok(keys)
}

fn scan_orphan_cache_files(app_data_dir: &Path, referenced: &HashSet<String>) -> Vec<OrphanCacheEntry> {
    let mut orphans = Vec::new();
    for root in cache_roots(app_data_dir) {
        if !root.is_dir() {
            continue;
        }
        let root_str = root.to_string_lossy().to_string();
        for entry in WalkDir::new(&root).follow_links(false).into_iter().flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let path_str = match path.to_str() {
                Some(s) => s,
                None => continue,
            };
            // Safety: only consider files under cache roots
            if !path_is_under(path_str, &root_str) {
                continue;
            }
            let key = normalize_db_path(path_str);
            if referenced.contains(&key) {
                continue;
            }
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            orphans.push(OrphanCacheEntry {
                path: key,
                kind: classify_cache_kind(path).to_string(),
                size_bytes,
            });
        }
    }
    orphans.sort_by(|a, b| a.path.cmp(&b.path));
    orphans
}

fn entry_from_snapshot(snap: FilePersonalSnapshot) -> MissingFileEntry {
    let flags = PersonalDataFlags::from_snapshot(&snap);
    let has_personal_data = flags.any();
    MissingFileEntry {
        file_id: snap.id,
        path: snap.path,
        size: snap.size,
        phash: snap.phash,
        status: snap.status,
        has_personal_data,
        personal_data: flags,
    }
}

/// Read-only check: list missing files and orphan caches. Never writes.
pub fn check_missing_files(db: &Database, app_data_dir: &Path) -> Result<MissingReconcileReport> {
    let snapshots = db
        .list_file_personal_snapshots()
        .context("list file personal snapshots")?;

    let mut with_personal = Vec::new();
    let mut without_personal = Vec::new();
    for snap in snapshots {
        if path_exists_on_disk(&snap.path) {
            continue;
        }
        let entry = entry_from_snapshot(snap);
        if entry.has_personal_data {
            with_personal.push(entry);
        } else {
            without_personal.push(entry);
        }
    }

    let referenced = collect_referenced_cache_keys(db)?;
    let orphan_cache = scan_orphan_cache_files(app_data_dir, &referenced);
    let orphan_cache_bytes = orphan_cache.iter().map(|o| o.size_bytes).sum();

    let summary = MissingReconcileSummary {
        missing_with_personal_data_count: with_personal.len(),
        missing_without_personal_data_count: without_personal.len(),
        orphan_cache_count: orphan_cache.len(),
        orphan_cache_bytes,
    };

    Ok(MissingReconcileReport {
        missing_with_personal_data: with_personal,
        missing_without_personal_data: without_personal,
        orphan_cache,
        summary,
    })
}

fn safe_delete_cache_file(path: &str, allowed_roots: &[String]) -> Result<u64> {
    if path.trim().is_empty() {
        bail!("refusing to delete empty cache path");
    }
    if !path_is_under_any(path, allowed_roots) {
        bail!("refusing to delete path outside cache dirs: {path}");
    }
    let p = Path::new(path);
    if !p.exists() {
        return Ok(0);
    }
    if !p.is_file() {
        bail!("refusing to delete non-file path: {path}");
    }
    let size = p.metadata().map(|m| m.len()).unwrap_or(0);
    fs::remove_file(p).with_context(|| format!("delete orphan cache {path}"))?;
    Ok(size)
}

/// Confirmed cleanup after a read-only check. Personal-data rows are only marked missing.
pub fn cleanup_missing_files(
    db: &Database,
    app_data_dir: &Path,
    options: &MissingCleanupOptions,
) -> Result<MissingCleanupResult> {
    let report = check_missing_files(db, app_data_dir)?;
    let mut result = MissingCleanupResult {
        skipped_personal_data_row_count: report.missing_with_personal_data.len(),
        ..MissingCleanupResult::default()
    };

    for entry in &report.missing_with_personal_data {
        if entry.status != file_status::missing {
            db.update_file_status(entry.file_id, file_status::missing)
                .with_context(|| format!("mark missing file_id={}", entry.file_id))?;
            result.marked_missing_count += 1;
        }
    }

    // Rows without personal data: always mark missing first when kept; delete only if opted in
    if options.delete_rows_without_personal_data {
        for entry in &report.missing_without_personal_data {
            // Never delete if personal data appeared between check and cleanup
            let snap = db
                .get_file_personal_snapshot(entry.file_id)
                .with_context(|| format!("recheck personal data file_id={}", entry.file_id))?;
            if let Some(snap) = snap {
                if PersonalDataFlags::from_snapshot(&snap).any() {
                    if snap.status != file_status::missing {
                        db.update_file_status(entry.file_id, file_status::missing)?;
                        result.marked_missing_count += 1;
                    }
                    result.skipped_personal_data_row_count += 1;
                    continue;
                }
            }
            db.delete_file_record(entry.file_id)
                .with_context(|| format!("delete empty missing file_id={}", entry.file_id))?;
            result.deleted_row_count += 1;
        }
    } else {
        for entry in &report.missing_without_personal_data {
            if entry.status != file_status::missing {
                db.update_file_status(entry.file_id, file_status::missing)
                    .with_context(|| format!("mark missing file_id={}", entry.file_id))?;
                result.marked_missing_count += 1;
            }
        }
    }

    if options.delete_orphan_cache {
        let referenced = collect_referenced_cache_keys(db)?;
        let orphans = scan_orphan_cache_files(app_data_dir, &referenced);
        let allowed: Vec<String> = cache_roots(app_data_dir)
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        for orphan in orphans {
            match safe_delete_cache_file(&orphan.path, &allowed) {
                Ok(bytes) => {
                    result.deleted_orphan_cache_count += 1;
                    result.deleted_orphan_cache_bytes += bytes;
                }
                Err(e) => {
                    eprintln!("warn: orphan cache delete skipped: {e:#}");
                }
            }
        }
    }

    Ok(result)
}

pub fn check_missing_files_locked(
    db: &Arc<Mutex<Database>>,
    app_data_dir: &Path,
) -> Result<MissingReconcileReport> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("database lock error: {e}"))?;
    check_missing_files(&guard, app_data_dir)
}

pub fn cleanup_missing_files_locked(
    db: &Arc<Mutex<Database>>,
    app_data_dir: &Path,
    options: &MissingCleanupOptions,
) -> Result<MissingCleanupResult> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("database lock error: {e}"))?;
    cleanup_missing_files(&guard, app_data_dir, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::metadata_merge;
    use std::io::Write;
    use tempfile::TempDir;

    fn open_db(dir: &Path) -> Database {
        let path = dir.join("test.db");
        Database::new(path.to_str().unwrap()).expect("db")
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn check_is_strictly_read_only() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("gone.mp4");
        write_file(&video, b"abc");
        let id = db
            .insert_file(video.to_str().unwrap(), 3, Some("aabb".into()))
            .unwrap();
        db.set_file_rating(id, Some(5)).unwrap();
        fs::remove_file(&video).unwrap();

        let cover_dir = cover_output_dir(tmp.path());
        fs::create_dir_all(&cover_dir).unwrap();
        let orphan = cover_dir.join("cover_orphan.jpg");
        write_file(&orphan, b"cover-bytes");

        let before = db.list_file_personal_snapshots().unwrap();
        let before_status: Vec<_> = before
            .iter()
            .map(|s| (s.id, s.status.clone(), s.rating, s.path.clone()))
            .collect();

        let report = check_missing_files(&db, tmp.path()).expect("check");
        assert_eq!(report.summary.missing_with_personal_data_count, 1);
        assert_eq!(report.summary.orphan_cache_count, 1);
        assert!(orphan.exists(), "check must not delete orphan cache");

        let after = db.list_file_personal_snapshots().unwrap();
        let after_status: Vec<_> = after
            .iter()
            .map(|s| (s.id, s.status.clone(), s.rating, s.path.clone()))
            .collect();
        assert_eq!(before_status, after_status, "check must not mutate DB");
        assert_eq!(after[0].status, "ready");
    }

    #[test]
    fn cleanup_keeps_personal_data_rows_and_marks_missing() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("rated.mp4");
        write_file(&video, b"xyz");
        let id = db
            .insert_file(video.to_str().unwrap(), 3, Some("1122".into()))
            .unwrap();
        db.set_file_rating(id, Some(4)).unwrap();
        fs::remove_file(&video).unwrap();

        let result = cleanup_missing_files(
            &db,
            tmp.path(),
            &MissingCleanupOptions {
                delete_orphan_cache: false,
                delete_rows_without_personal_data: true,
            },
        )
        .unwrap();

        assert_eq!(result.deleted_row_count, 0);
        assert_eq!(result.marked_missing_count, 1);
        assert_eq!(result.skipped_personal_data_row_count, 1);
        let row = db.get_file_by_id(id).unwrap();
        assert_eq!(row.status, file_status::missing);
        assert_eq!(row.rating, Some(4));
    }

    #[test]
    fn cleanup_can_delete_rows_without_personal_data() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("empty.mp4");
        write_file(&video, b"no-meta");
        let id = db
            .insert_file(video.to_str().unwrap(), 7, None)
            .unwrap();
        fs::remove_file(&video).unwrap();

        let result = cleanup_missing_files(
            &db,
            tmp.path(),
            &MissingCleanupOptions {
                delete_orphan_cache: false,
                delete_rows_without_personal_data: true,
            },
        )
        .unwrap();
        assert_eq!(result.deleted_row_count, 1);
        assert!(db.get_file_by_id(id).is_err());
    }

    #[test]
    fn cleanup_default_keeps_empty_rows_but_marks_missing() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("empty2.mp4");
        write_file(&video, b"no-meta");
        let id = db
            .insert_file(video.to_str().unwrap(), 7, None)
            .unwrap();
        fs::remove_file(&video).unwrap();

        let result = cleanup_missing_files(&db, tmp.path(), &MissingCleanupOptions::default())
            .unwrap();
        assert_eq!(result.deleted_row_count, 0);
        assert_eq!(result.marked_missing_count, 1);
        assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::missing);
    }

    #[test]
    fn cleanup_deletes_orphan_cache_only_under_cache_dirs() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());

        let cover_dir = cover_output_dir(tmp.path());
        let sprite_dir = sprite_output_dir(tmp.path());
        fs::create_dir_all(&cover_dir).unwrap();
        fs::create_dir_all(&sprite_dir).unwrap();

        let orphan_cover = cover_dir.join("cover_99.jpg");
        let orphan_sprite = sprite_dir.join("sprite_99.jpg");
        let orphan_vtt = sprite_dir.join("sprite_99.vtt");
        write_file(&orphan_cover, b"c");
        write_file(&orphan_sprite, b"s");
        write_file(&orphan_vtt, b"WEBVTT\n");

        let outside = tmp.path().join("outside.jpg");
        write_file(&outside, b"do-not-delete");

        // Referenced cover must be kept
        let kept = cover_dir.join("cover_keep.jpg");
        write_file(&kept, b"keep");
        let video = tmp.path().join("alive.mp4");
        write_file(&video, b"alive");
        let id = db.insert_file(video.to_str().unwrap(), 5, None).unwrap();
        db.set_cover_image(id, kept.to_str().unwrap()).unwrap();

        let result = cleanup_missing_files(
            &db,
            tmp.path(),
            &MissingCleanupOptions {
                delete_orphan_cache: true,
                delete_rows_without_personal_data: false,
            },
        )
        .unwrap();

        assert!(result.deleted_orphan_cache_count >= 3);
        assert!(!orphan_cover.exists());
        assert!(!orphan_sprite.exists());
        assert!(!orphan_vtt.exists());
        assert!(kept.exists());
        assert!(outside.exists());
    }

    #[test]
    fn reattach_moved_path_by_size_and_phash_preserves_personal_data() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let old_path = tmp.path().join("old.mp4");
        let new_path = tmp.path().join("moved").join("new.mp4");
        write_file(&old_path, b"payload-bytes");
        let id = db
            .insert_file(
                old_path.to_str().unwrap(),
                13,
                Some("deadbeefdeadbeef".into()),
            )
            .unwrap();
        db.set_file_rating(id, Some(5)).unwrap();
        let tag = db
            .get_or_create_tag("fav", Some(metadata_merge::tag_category.into()))
            .unwrap();
        db.add_file_tag(id, tag, 1.0).unwrap();
        db.lock_metadata_field_manual(id, "title").unwrap();
        db.update_file_status(id, file_status::missing).unwrap();
        fs::remove_file(&old_path).unwrap();

        write_file(&new_path, b"payload-bytes");
        let reattached = db
            .reattach_missing_by_identity(
                new_path.to_str().unwrap(),
                13,
                "deadbeefdeadbeef",
                Some(123),
            )
            .unwrap();
        assert_eq!(reattached, Some(id));

        let row = db.get_file_by_id(id).unwrap();
        assert_eq!(row.status, file_status::ready);
        assert_eq!(row.rating, Some(5));
        assert_eq!(normalize_db_path(&row.path), normalize_db_path(new_path.to_str().unwrap()));
        assert_eq!(db.get_file_tags(id).unwrap().len(), 1);
        let prov = db.get_field_provenance(id, "title").unwrap().unwrap();
        assert!(prov.locked);
    }

    #[test]
    fn absorb_provisional_into_missing_after_phash() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let old_path = tmp.path().join("orig.mp4");
        write_file(&old_path, b"same");
        let missing_id = db
            .insert_file(old_path.to_str().unwrap(), 4, Some("abcdabcdabcdabcd".into()))
            .unwrap();
        db.set_file_rating(missing_id, Some(3)).unwrap();
        db.record_file_play(missing_id).unwrap();
        db.update_file_status(missing_id, file_status::missing).unwrap();
        fs::remove_file(&old_path).unwrap();

        let new_path = tmp.path().join("elsewhere.mp4");
        write_file(&new_path, b"same");
        let provisional = db
            .insert_file(new_path.to_str().unwrap(), 4, None)
            .unwrap();
        db.update_file_phash(provisional, "abcdabcdabcdabcd")
            .unwrap();

        let survivor = db
            .absorb_provisional_into_missing(provisional)
            .unwrap();
        assert_eq!(survivor, Some(missing_id));
        assert!(db.get_file_by_id(provisional).is_err());
        let row = db.get_file_by_id(missing_id).unwrap();
        assert_eq!(row.status, file_status::ready);
        assert_eq!(row.rating, Some(3));
        assert!(row.play_count >= 1);
        assert_eq!(
            normalize_db_path(&row.path),
            normalize_db_path(new_path.to_str().unwrap())
        );
    }

    #[test]
    fn safe_delete_refuses_paths_outside_cache_roots() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("secret.txt");
        write_file(&outside, b"secret");
        let roots = vec![cover_output_dir(tmp.path())
            .to_string_lossy()
            .to_string()];
        let err = safe_delete_cache_file(outside.to_str().unwrap(), &roots).unwrap_err();
        assert!(err.to_string().contains("outside cache"));
        assert!(outside.exists());
    }

    #[test]
    fn personal_flags_detect_studio_actors_and_locks() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("meta.mp4");
        write_file(&video, b"x");
        let id = db.insert_file(video.to_str().unwrap(), 1, None).unwrap();
        db.update_metadata(&crate::database::Metadata {
            file_id: id,
            title: Some("t".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .unwrap();
        let actor = db
            .get_or_create_tag("Ann", Some(metadata_merge::actor_category.into()))
            .unwrap();
        db.add_file_tag(id, actor, 1.0).unwrap();
        db.lock_metadata_field_manual(id, "studio").unwrap();
        fs::remove_file(&video).unwrap();

        let report = check_missing_files(&db, tmp.path()).unwrap();
        assert_eq!(report.missing_with_personal_data.len(), 1);
        let flags = &report.missing_with_personal_data[0].personal_data;
        assert!(flags.studio);
        assert!(flags.actors);
        assert!(flags.locked_fields);
        assert!(!flags.rating);
    }
}
