//! Two-phase missing-file reconciliation (#74)
//!
//! Phase 1 check is strictly read-only (no DB writes, no deletes).
//! Phase 2 cleanup marks protected rows as missing, optionally deletes
//! empty unprotected rows, and removes unreferenced cover/sprite/VTT cache
//! files that lie under the app cache directories.

use crate::database::{Database, FilePersonalSnapshot};
use crate::file_status;
use crate::path_template::{normalize_db_path, path_is_under, path_is_under_any};
use crate::pipeline::source_parent_reachable;
use crate::scanner::{cover_output_dir, sprite_output_dir};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

#[allow(non_upper_case_globals)]
const orphan_kind_cover: &str = "cover";

#[allow(non_upper_case_globals)]
const orphan_kind_sprite: &str = "sprite";

#[allow(non_upper_case_globals)]
const orphan_kind_vtt: &str = "vtt";

/// Skip cache files newer than this so in-flight cover/sprite staging is safe (#74 B3)
#[allow(non_upper_case_globals)]
const orphan_cache_min_age: Duration = Duration::from_secs(5 * 60);

#[cfg(any(test, feature = "test-support"))]
mod orphan_age_override {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static min_age: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub fn set(min_age_value: Option<Duration>) {
        min_age.with(|c| c.set(min_age_value));
    }

    pub fn clear() {
        set(None);
    }

    pub fn get() -> Option<Duration> {
        min_age.with(|c| c.get())
    }
}

fn effective_orphan_cache_min_age() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(overridden) = orphan_age_override::get() {
        return overridden;
    }
    orphan_cache_min_age
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonalDataFlags {
    pub rating: bool,
    pub tags: bool,
    pub actors: bool,
    pub studio: bool,
    pub play_stats: bool,
    pub locked_fields: bool,
    /// Any Metadata row (scraped or cover/sprite) — treat as protected (#74 B4)
    #[serde(default)]
    pub metadata: bool,
    /// Files.organized_at set — treat as protected (#74 B4)
    #[serde(default)]
    pub organized: bool,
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
            metadata: snap.has_metadata,
            organized: snap.is_organized,
        }
    }

    /// User personal data only (rating / tags / play / locks / studio)
    pub fn has_user_personal_data(&self) -> bool {
        self.rating
            || self.tags
            || self.actors
            || self.studio
            || self.play_stats
            || self.locked_fields
    }

    /// Must never be hard-deleted during cleanup
    pub fn is_protected(&self) -> bool {
        self.has_user_personal_data() || self.metadata || self.organized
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
    /// Delete DB rows that have no protected value (default false for safety)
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
    /// Rows skipped because parent volume looks offline (#74 B4)
    #[serde(default)]
    pub skipped_offline_row_count: usize,
    /// Orphan cache deletion skipped due to active scan/media work (#74 B3)
    #[serde(default)]
    pub orphan_cache_skipped_busy: bool,
}

/// Cache roots used for orphan detection and safe deletion
pub fn cache_roots(app_data_dir: &Path) -> Vec<PathBuf> {
    vec![
        cover_output_dir(app_data_dir),
        sprite_output_dir(app_data_dir),
    ]
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Length of the part of `path` that names the drive, share or mounted disk:
/// `D:`, `//server/share`, `/Volumes/Name`, `/media/user/Name`
fn volume_len(path: &str) -> Option<usize> {
    let names_after = |start: usize, names: usize| {
        let rest = &path[start..];
        let mut ends = rest.match_indices(is_separator).map(|(i, _)| start + i);
        ends.nth(names - 1).filter(|end| *end > start)
    };
    // A folder that stands for the disks of a computer
    #[cfg(test)]
    if let Some(at) = path.find(tests::volumes_dir) {
        return names_after(at + tests::volumes_dir.len() + 1, 1);
    }
    let bytes = path.as_bytes();
    if bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(2);
    }
    if path.starts_with("//") || path.starts_with("\\\\") {
        return names_after(2, 2);
    }
    // Desktops mount below a folder of the user
    let user = std::env::var("USER").unwrap_or_default();
    for (parent, names) in [
        ("/Volumes/".to_string(), 1),
        ("/mnt/".to_string(), 1),
        ("/run/media/".to_string(), 2),
        (format!("/media/{user}/"), 1),
        ("/media/".to_string(), 1),
    ] {
        if path.starts_with(&parent) && !parent.contains("//") {
            return names_after(parent.len(), names);
        }
    }
    None
}

fn volume_root(path: &str) -> Option<PathBuf> {
    volume_len(path).map(|len| {
        // `D:` alone is the current folder on that drive
        let end = path[len..].chars().next().map_or(len, |c| len + c.len_utf8());
        PathBuf::from(&path[..end])
    })
}

/// The first folder of `path` on its drive: another disk may be there under the same name
fn first_folder(path: &str) -> Option<PathBuf> {
    let start = volume_len(path)? + 1;
    let end = start + path.get(start..)?.find(is_separator)?;
    Some(PathBuf::from(&path[..end]))
}

fn same_disk(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    let disk = |path: &Path| std::os::unix::fs::MetadataExt::dev(&fs::metadata(path).ok()?).into();
    #[cfg(not(unix))]
    let disk = |path: &Path| Some(crate::path_template::disk_number(path)).filter(|n| *n != 0);
    let (a, b): (Option<u64>, Option<u64>) = (disk(a), disk(b));
    a.is_some() && a == b
}

/// Whether the file at `old`, which is not there, may still be on a disk that is away.
/// Otherwise it was renamed or moved, and is the file at `new` now. When another disk has the
/// name of the first one and a copy of its folders, the two cases look the same. So do they
/// for a folder on the computer's own disk that is watched and got another place and name: it
/// could be a disk that is mounted there, so the answer is yes.
pub(crate) fn may_return(old: &str, new: &str, watched: &[PathBuf]) -> bool {
    if volume_root(old).is_some_and(|root| !root.is_dir()) {
        return true;
    }
    // A drive with a name is connected by now, so its folders were moved around
    let same_place = volume_root(old).is_some() && may_be_same_place(old, new);
    let (old, new) = (Path::new(old), Path::new(new));
    if !old.ancestors().skip(1).find(|p| p.exists()).is_some_and(|p| same_disk(p, new)) {
        return true;
    }
    // A folder that was renamed still has everything at the same place inside
    let first = old.to_str().and_then(first_folder);
    first.iter().chain(watched).any(|root| {
        old.strip_prefix(root)
            .is_ok_and(|inside| !root.is_dir() && !same_place && !new.ends_with(inside))
    })
}

/// Names of the file and its folder, and the path within its drive
fn place_in_volume(path: &str) -> (&str, Option<(&str, &str)>) {
    let within = &path[volume_len(path).unwrap_or(0)..];
    let mut names = within.rsplit(['/', '\\']);
    let file = names.next().unwrap_or_default();
    (within, names.next().filter(|folder| !folder.is_empty()).map(|folder| (folder, file)))
}

/// Whether a file with the same content may be the one at `old`, although its drive is
/// mounted under another name now. Mounting may also start at another folder of the drive.
pub(crate) fn may_be_same_place(old: &str, new: &str) -> bool {
    let (old, new) = (place_in_volume(old), place_in_volume(new));
    old.0 == new.0 || (old.1.is_some() && old.1 == new.1)
}

/// Tells files on a drive that is not connected from deleted ones. Looks at each drive once.
pub(crate) struct DriveCheck {
    watched: Vec<PathBuf>,
    offline: HashMap<PathBuf, bool>,
}

impl DriveCheck {
    /// `watched`: folders the user watches, which can be mounted anywhere
    pub(crate) fn new(watched: Vec<PathBuf>) -> Self {
        Self { watched, offline: HashMap::new() }
    }

    fn roots(&self, path: &str) -> Vec<PathBuf> {
        let watched = self.watched.iter().filter(|root| Path::new(path).starts_with(root));
        let volume = volume_root(path).into_iter().chain(first_folder(path));
        volume.chain(watched.cloned()).collect()
    }

    pub(crate) fn is_offline(&mut self, path: &str) -> bool {
        self.roots(path).into_iter().any(|root| {
            *self.offline.entry(root).or_insert_with_key(|root| !root.is_dir())
        })
    }

    /// The drive may have gone away since the last look
    pub(crate) fn look_again(&mut self, path: &str) {
        for root in self.roots(path) {
            self.offline.remove(&root);
        }
    }
}

fn path_exists_on_disk(path: &str) -> bool {
    #[cfg(test)]
    tests::on_disk_look(path);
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
                let jpg = p.with_extension("jpg");
                keys.insert(normalize_db_path(&jpg.to_string_lossy()));
                let vtt = p.with_extension("vtt");
                keys.insert(normalize_db_path(&vtt.to_string_lossy()));
            }
        }
    }
    Ok(keys)
}

fn file_mtime_age(path: &Path) -> Option<Duration> {
    let modified = path.metadata().ok()?.modified().ok()?;
    SystemTime::now().duration_since(modified).ok()
}

fn scan_orphan_cache_files(app_data_dir: &Path, referenced: &HashSet<String>) -> Vec<OrphanCacheEntry> {
    let min_age = effective_orphan_cache_min_age();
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
            if !path_is_under(path_str, &root_str) {
                continue;
            }
            let key = normalize_db_path(path_str);
            if referenced.contains(&key) {
                continue;
            }
            // #74 B3: skip recently written staging / new cache files
            match file_mtime_age(path) {
                Some(age) if age < min_age => continue,
                None => continue,
                Some(_) => {}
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
    let has_personal_data = flags.is_protected();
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

fn build_report_from_parts(
    snapshots: Vec<FilePersonalSnapshot>,
    referenced: HashSet<String>,
    app_data_dir: &Path,
) -> MissingReconcileReport {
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

    let orphan_cache = scan_orphan_cache_files(app_data_dir, &referenced);
    let orphan_cache_bytes = orphan_cache.iter().map(|o| o.size_bytes).sum();
    let summary = MissingReconcileSummary {
        missing_with_personal_data_count: with_personal.len(),
        missing_without_personal_data_count: without_personal.len(),
        orphan_cache_count: orphan_cache.len(),
        orphan_cache_bytes,
    };

    MissingReconcileReport {
        missing_with_personal_data: with_personal,
        missing_without_personal_data: without_personal,
        orphan_cache,
        summary,
    }
}

/// Read-only check: list missing files and orphan caches. Never writes.
#[cfg(any(test, feature = "test-support"))]
pub fn check_missing_files(db: &Database, app_data_dir: &Path) -> Result<MissingReconcileReport> {
    let snapshots = db
        .list_file_personal_snapshots()
        .context("list file personal snapshots")?;
    let referenced = collect_referenced_cache_keys(db)?;
    Ok(build_report_from_parts(snapshots, referenced, app_data_dir))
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
    // Re-check age at delete time (#74 B3)
    let min_age = effective_orphan_cache_min_age();
    if let Some(age) = file_mtime_age(p) {
        if age < min_age {
            bail!("refusing to delete recently modified cache file: {path}");
        }
    } else {
        bail!("refusing to delete cache file without readable mtime: {path}");
    }
    let size = p.metadata().map(|m| m.len()).unwrap_or(0);
    fs::remove_file(p).with_context(|| format!("delete orphan cache {path}"))?;
    Ok(size)
}

/// Bring missing and ready up to date with the disk. That can take minutes on a slow
/// drive, so the library is only locked to read the list and to change a row
pub fn reconcile_missing_files(db: &Arc<Mutex<Database>>) -> Result<usize> {
    let lock = || {
        db.lock()
            .map_err(|e| anyhow::anyhow!("database lock error: {e}"))
    };
    let rows = lock()?.list_file_paths_and_status()?;
    let mut changed = 0;
    for (id, path, status) in rows {
        let stale = path_exists_on_disk(&path) == (status == file_status::missing);
        // Reads the row again: it may have moved meanwhile
        if stale && lock()?.reconcile_file_missing_status(id)? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Reads the row again: the check ran without the lock, so the file may have moved
fn try_mark_missing(db: &Database, file_id: i64) -> Result<bool> {
    let file = db.get_file_by_id(file_id)?;
    if file.status == file_status::missing || path_exists_on_disk(&file.path) {
        return Ok(false);
    }
    db.update_file_status(file_id, file_status::missing)
        .with_context(|| format!("mark missing file_id={file_id}"))?;
    Ok(true)
}

fn row_blocks_hard_delete(snap: &FilePersonalSnapshot) -> bool {
    let flags = PersonalDataFlags::from_snapshot(snap);
    if flags.is_protected() {
        return true;
    }
    if snap.has_pending_move {
        return true;
    }
    snap.status == file_status::processing
        || snap.status == file_status::path_collision
        || snap.status == file_status::suspected_duplicate
}

/// Confirmed cleanup after a read-only check. Protected rows are only marked missing.
#[cfg(any(test, feature = "test-support"))]
pub fn cleanup_missing_files(
    db: &Database,
    app_data_dir: &Path,
    options: &MissingCleanupOptions,
) -> Result<MissingCleanupResult> {
    let report = check_missing_files(db, app_data_dir)?;
    cleanup_missing_files_with_report(db, app_data_dir, options, report)
}

pub fn check_missing_files_locked(
    db: &Arc<Mutex<Database>>,
    app_data_dir: &Path,
) -> Result<MissingReconcileReport> {
    // Hold the lock only for DB reads; path exists() runs unlocked (#74 nit)
    let (snapshots, referenced) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("database lock error: {e}"))?;
        let snapshots = guard
            .list_file_personal_snapshots()
            .context("list file personal snapshots")?;
        let referenced = collect_referenced_cache_keys(&guard)?;
        (snapshots, referenced)
    };
    Ok(build_report_from_parts(snapshots, referenced, app_data_dir))
}

pub fn cleanup_missing_files_locked(
    db: &Arc<Mutex<Database>>,
    app_data_dir: &Path,
    options: &MissingCleanupOptions,
) -> Result<MissingCleanupResult> {
    // Only the files found missing are looked at again under the lock
    let report = check_missing_files_locked(db, app_data_dir)?;
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("database lock error: {e}"))?;
    cleanup_missing_files_with_report(&guard, app_data_dir, options, report)
}

fn cleanup_missing_files_with_report(
    db: &Database,
    app_data_dir: &Path,
    options: &MissingCleanupOptions,
    report: MissingReconcileReport,
) -> Result<MissingCleanupResult> {
    let mut result = MissingCleanupResult {
        skipped_personal_data_row_count: report.missing_with_personal_data.len(),
        ..MissingCleanupResult::default()
    };

    for entry in &report.missing_with_personal_data {
        match try_mark_missing(db, entry.file_id) {
            Ok(true) => result.marked_missing_count += 1,
            Ok(false) => {}
            Err(e) => eprintln!("warn: mark protected missing failed: {e:#}"),
        }
    }

    if options.delete_rows_without_personal_data {
        for entry in &report.missing_without_personal_data {
            // Offline volume: parent unreachable → never hard-delete (#74 B4)
            if !source_parent_reachable(Path::new(&entry.path)) {
                match try_mark_missing(db, entry.file_id) {
                    Ok(true) => result.marked_missing_count += 1,
                    Ok(false) => {}
                    Err(e) => eprintln!("warn: mark offline missing failed: {e:#}"),
                }
                result.skipped_offline_row_count += 1;
                continue;
            }

            if path_exists_on_disk(&entry.path) {
                continue;
            }

            let snap = match db.get_file_personal_snapshot(entry.file_id) {
                Ok(Some(s)) => s,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("warn: recheck snapshot failed file_id={}: {e}", entry.file_id);
                    continue;
                }
            };

            if row_blocks_hard_delete(&snap) {
                match try_mark_missing(db, entry.file_id) {
                    Ok(true) => result.marked_missing_count += 1,
                    Ok(false) => {}
                    Err(e) => eprintln!("warn: mark protected-on-recheck failed: {e:#}"),
                }
                if PersonalDataFlags::from_snapshot(&snap).is_protected() {
                    result.skipped_personal_data_row_count += 1;
                }
                continue;
            }

            if path_exists_on_disk(&snap.path) {
                continue;
            }
            if !source_parent_reachable(Path::new(&snap.path)) {
                match try_mark_missing(db, entry.file_id) {
                    Ok(true) => result.marked_missing_count += 1,
                    Ok(false) => {}
                    Err(e) => eprintln!("warn: mark offline-on-recheck failed: {e:#}"),
                }
                result.skipped_offline_row_count += 1;
                continue;
            }

            match db.delete_file_record(entry.file_id) {
                Ok(()) => result.deleted_row_count += 1,
                Err(e) => {
                    eprintln!(
                        "warn: delete empty missing file_id={} skipped: {e}",
                        entry.file_id
                    );
                    let _ = try_mark_missing(db, entry.file_id);
                }
            }
        }
    } else {
        for entry in &report.missing_without_personal_data {
            match try_mark_missing(db, entry.file_id) {
                Ok(true) => result.marked_missing_count += 1,
                Ok(false) => {}
                Err(e) => eprintln!("warn: mark empty missing failed: {e:#}"),
            }
        }
    }

    if options.delete_orphan_cache {
        let busy = db.has_active_media_work().unwrap_or(true);
        if busy {
            result.orphan_cache_skipped_busy = true;
            eprintln!("warn: skip orphan cache cleanup while media/scan work is active");
        } else {
            let referenced = collect_referenced_cache_keys(db)
                .context("無法確認哪些封面仍在使用，未清理快取")?;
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
                    Err(e) => eprintln!("warn: orphan cache delete skipped: {e:#}"),
                }
            }
        }
    }

    Ok(result)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_hooks {
    pub use super::orphan_age_override::{clear, set};
}

#[cfg(test)]
pub(crate) mod tests {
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

    thread_local! {
        #[allow(non_upper_case_globals)]
        static watched: std::cell::RefCell<Option<Arc<Mutex<Database>>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Called for every look at the disk; the library must be free meanwhile
    pub(super) fn on_disk_look(path: &str) {
        watched.with_borrow(|db| {
            if let Some(db) = db.as_ref().filter(|_| !path.contains("gone")) {
                assert!(db.try_lock().is_ok(), "library is locked while looking at {path}");
            }
        });
    }

    fn library_with_a_missing_file(dir: &Path) -> (Arc<Mutex<Database>>, i64) {
        let db = open_db(dir);
        for name in ["a.mp4", "b.mp4"] {
            let path = dir.join(name);
            write_file(&path, b"x");
            db.insert_file(path.to_str().unwrap(), 1, None).unwrap();
        }
        let gone = db.insert_file(dir.join("gone.mp4").to_str().unwrap(), 1, None).unwrap();
        let db = Arc::new(Mutex::new(db));
        watched.set(Some(Arc::clone(&db)));
        (db, gone)
    }

    #[test]
    fn looking_at_the_disk_leaves_the_library_free() {
        let tmp = TempDir::new().unwrap();
        let (db, gone) = library_with_a_missing_file(tmp.path());
        assert_eq!(reconcile_missing_files(&db).unwrap(), 1);
        let status = |id| db.lock().unwrap().get_file_by_id(id).unwrap().status;
        assert_eq!(status(gone), file_status::missing);
        write_file(&tmp.path().join("gone.mp4"), b"x");
        assert_eq!(reconcile_missing_files(&db).unwrap(), 1);
        assert_eq!(status(gone), file_status::ready);
        assert_eq!(reconcile_missing_files(&db).unwrap(), 0);

        fs::remove_file(tmp.path().join("gone.mp4")).unwrap();
        let options = MissingCleanupOptions {
            delete_rows_without_personal_data: true,
            ..Default::default()
        };
        let result = cleanup_missing_files_locked(&db, tmp.path(), &options).unwrap();
        assert_eq!(result.deleted_row_count, 1);
        watched.set(None);
    }

    #[test]
    fn a_file_that_moved_during_the_check_is_not_marked_missing() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let old = tmp.path().join("old.mp4");
        let id = db.insert_file(old.to_str().unwrap(), 1, None).unwrap();
        let report = check_missing_files(&db, tmp.path()).unwrap();
        assert_eq!(report.missing_without_personal_data.len(), 1);
        let new = tmp.path().join("new.mp4");
        write_file(&new, b"x");
        db.update_file_path(id, new.to_str().unwrap()).unwrap();
        let options = MissingCleanupOptions::default();
        let result =
            cleanup_missing_files_with_report(&db, tmp.path(), &options, report).unwrap();
        assert_eq!(result.marked_missing_count, 0);
        assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::ready);
    }

    #[test]
    fn check_is_strictly_read_only() {
        let tmp = TempDir::new().unwrap();
        orphan_age_override::set(Some(Duration::from_secs(0)));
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
        let changes_before = db.sqlite_total_changes();

        let report = check_missing_files(&db, tmp.path()).expect("check");
        assert_eq!(report.summary.missing_with_personal_data_count, 1);
        assert_eq!(report.summary.orphan_cache_count, 1);
        assert!(orphan.exists(), "check must not delete orphan cache");
        assert_eq!(
            db.sqlite_total_changes(),
            changes_before,
            "check must not write DB"
        );

        let after = db.list_file_personal_snapshots().unwrap();
        let after_status: Vec<_> = after
            .iter()
            .map(|s| (s.id, s.status.clone(), s.rating, s.path.clone()))
            .collect();
        assert_eq!(before_status, after_status, "check must not mutate DB");
        assert_eq!(after[0].status, "ready");
        orphan_age_override::clear();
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
    fn cleanup_protects_metadata_and_organized_rows() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let meta_path = tmp.path().join("scraped.mp4");
        let org_path = tmp.path().join("organized.mp4");
        write_file(&meta_path, b"meta");
        write_file(&org_path, b"org");
        let meta_id = db.insert_file(meta_path.to_str().unwrap(), 4, None).unwrap();
        db.update_metadata(&crate::database::Metadata {
            file_id: meta_id,
            title: Some("t".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("avdc".into()),
        })
        .unwrap();
        let org_id = db.insert_file(org_path.to_str().unwrap(), 3, None).unwrap();
        db.mark_file_organized(org_id).unwrap();
        fs::remove_file(&meta_path).unwrap();
        fs::remove_file(&org_path).unwrap();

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
        assert!(db.get_file_by_id(meta_id).is_ok());
        assert!(db.get_file_by_id(org_id).is_ok());
        assert_eq!(db.get_file_by_id(meta_id).unwrap().status, file_status::missing);
        assert_eq!(db.get_file_by_id(org_id).unwrap().status, file_status::missing);
    }

    #[test]
    fn cleanup_skips_hard_delete_when_parent_unreachable() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        // Parent dir does not exist → offline volume semantics
        let offline = tmp.path().join("offline-mount").join("clip.mp4");
        let id = db
            .upsert_file(offline.to_str().unwrap(), 9, None)
            .unwrap()
            .0;
        assert!(!source_parent_reachable(Path::new(&offline)));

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
        assert!(result.skipped_offline_row_count >= 1);
        assert!(db.get_file_by_id(id).is_ok());
        assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::missing);
    }

    #[test]
    fn cleanup_can_delete_rows_without_personal_data() {
        let tmp = TempDir::new().unwrap();
        orphan_age_override::set(Some(Duration::from_secs(0)));
        let db = open_db(tmp.path());
        let video = tmp.path().join("empty.mp4");
        write_file(&video, b"no-meta");
        let id = db.insert_file(video.to_str().unwrap(), 7, None).unwrap();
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
        orphan_age_override::clear();
    }

    #[test]
    fn cleanup_default_keeps_empty_rows_but_marks_missing() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let video = tmp.path().join("empty2.mp4");
        write_file(&video, b"no-meta");
        let id = db.insert_file(video.to_str().unwrap(), 7, None).unwrap();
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
        orphan_age_override::set(Some(Duration::from_secs(0)));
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
        orphan_age_override::clear();
    }

    #[test]
    fn a_scraped_cover_waiting_for_the_users_choice_is_in_use() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let id = db.insert_file("/v/a.mp4", 5, None).unwrap();
        let cover = cover_output_dir(tmp.path()).join("cover_avdc_1.jpg");
        let cover = cover.to_str().unwrap();
        rusqlite::Connection::open(tmp.path().join("test.db"))
            .unwrap()
            .execute(
                "INSERT INTO metadata_merge_pending
                    (file_id, field, proposed_value, proposed_source, scrape_round_id, created_at)
                 VALUES (?1, 'cover_image', ?2, 'avdc', 'r', '')",
                rusqlite::params![id, cover],
            )
            .unwrap();
        let used = collect_referenced_cache_keys(&db).unwrap();
        assert!(used.contains(&normalize_db_path(cover)), "{used:?}");
    }

    #[test]
    fn a_replaced_cover_is_in_use_while_the_change_can_be_undone() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let id = db.insert_file("/v/a.mp4", 5, None).unwrap();
        let cover = cover_output_dir(tmp.path()).join("cover_1_1.jpg");
        let cover = cover.to_str().unwrap();
        db.set_cover_image(id, cover).unwrap();
        rusqlite::Connection::open(tmp.path().join("test.db"))
            .unwrap()
            .execute(
                "INSERT INTO metadata_merge_pending
                    (file_id, field, current_value, proposed_value, proposed_source,
                     scrape_round_id, created_at)
                 VALUES (?1, 'cover_image', ?2, 'https://t/a.jpg', 'stashdb', 'r', '')",
                rusqlite::params![id, cover],
            )
            .unwrap();
        let batch = db.resolve_metadata_merge_pending(id, "cover_image", "adopt");
        let batch = batch.unwrap().unwrap();
        let in_use =
            || collect_referenced_cache_keys(&db).unwrap().contains(&normalize_db_path(cover));
        assert!(in_use(), "undo would bring it back");
        db.undo_metadata_change_batch(batch).unwrap();
        db.set_cover_image(id, "https://t/b.jpg").unwrap();
        assert!(!in_use(), "an undone change needs it no longer");
    }

    #[test]
    fn cleanup_keeps_every_cover_when_the_library_cannot_say_which_are_used() {
        let tmp = TempDir::new().unwrap();
        orphan_age_override::set(Some(Duration::from_secs(0)));
        let db = open_db(tmp.path());
        let used = cover_output_dir(tmp.path()).join("cover_used.jpg");
        write_file(&used, b"used");
        let video = tmp.path().join("alive.mp4");
        write_file(&video, b"alive");
        let id = db.insert_file(video.to_str().unwrap(), 5, None).unwrap();
        db.set_cover_image(id, used.to_str().unwrap()).unwrap();
        let report = check_missing_files(&db, tmp.path()).unwrap();
        // A value that cannot be read as text fails the whole reference query
        rusqlite::Connection::open(tmp.path().join("test.db"))
            .unwrap()
            .execute("UPDATE Metadata SET sprite_sheet_path = x'00'", [])
            .unwrap();
        collect_referenced_cache_keys(&db).expect_err("reference query fails");

        let options = MissingCleanupOptions {
            delete_orphan_cache: true,
            delete_rows_without_personal_data: false,
        };
        let outcome = cleanup_missing_files_with_report(&db, tmp.path(), &options, report);
        orphan_age_override::clear();
        assert!(used.exists());
        outcome.expect_err("the user must hear that nothing was cleaned");
    }

    #[test]
    fn cleanup_skips_recent_orphan_cache_files() {
        let tmp = TempDir::new().unwrap();
        // Default 5-minute min age: freshly written file must be kept
        orphan_age_override::clear();
        let db = open_db(tmp.path());
        let cover_dir = cover_output_dir(tmp.path());
        fs::create_dir_all(&cover_dir).unwrap();
        let recent = cover_dir.join("cover_fresh_1.jpg");
        write_file(&recent, b"fresh");

        let result = cleanup_missing_files(
            &db,
            tmp.path(),
            &MissingCleanupOptions {
                delete_orphan_cache: true,
                delete_rows_without_personal_data: false,
            },
        )
        .unwrap();
        assert!(recent.exists(), "recent staging cache must not be deleted");
        assert_eq!(result.deleted_orphan_cache_count, 0);
    }

    #[test]
    fn absorb_refuses_zero_size_and_ambiguous_matches() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let a = tmp.path().join("a.mp4");
        let b = tmp.path().join("b.mp4");
        write_file(&a, b"x");
        write_file(&b, b"y");
        let id_a = db
            .insert_file(a.to_str().unwrap(), 10, Some("samehashsamehash".into()))
            .unwrap();
        let id_b = db
            .insert_file(b.to_str().unwrap(), 10, Some("samehashsamehash".into()))
            .unwrap();
        // Gone too, and its size is not known
        let empty = tmp.path().join("empty.mp4");
        let id_empty = db
            .insert_file(empty.to_str().unwrap(), 0, Some("emptyhashemptyha".into()))
            .unwrap();
        for id in [id_a, id_b, id_empty] {
            db.update_file_status(id, file_status::missing).unwrap();
        }
        fs::remove_file(&a).unwrap();
        fs::remove_file(&b).unwrap();

        let new_path = tmp.path().join("c.mp4");
        write_file(&new_path, b"z");
        let absorb = |size, hash: &str| {
            let new = db
                .insert_file(new_path.to_str().unwrap(), size, Some(hash.into()))
                .unwrap();
            let survivor = db.absorb_provisional_into_missing(new).unwrap();
            db.delete_file_record(new).unwrap();
            survivor
        };
        assert_eq!(absorb(10, "samehashsamehash"), None, "ambiguous missing twins");
        assert_eq!(absorb(0, "emptyhashemptyha"), None, "size 0");
        db.delete_file_record(id_b).unwrap();
        assert_eq!(absorb(10, "samehashsamehash"), Some(id_a), "only one left");
    }

    #[test]
    fn absorb_provisional_into_missing_after_phash() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let old_path = tmp.path().join("orig.mp4");
        write_file(&old_path, b"same");
        let missing_id = db
            .insert_file(
                old_path.to_str().unwrap(),
                4,
                Some("abcdabcdabcdabcd".into()),
            )
            .unwrap();
        db.set_file_rating(missing_id, Some(3)).unwrap();
        let tag = db
            .get_or_create_tag("fav", Some(metadata_merge::tag_category.into()))
            .unwrap();
        db.add_file_tag(missing_id, tag, 1.0).unwrap();
        db.lock_metadata_field_manual(missing_id, "title").unwrap();
        db.record_file_play(missing_id).unwrap();
        db.update_file_status(missing_id, file_status::missing)
            .unwrap();
        fs::remove_file(&old_path).unwrap();

        let new_path = tmp.path().join("elsewhere.mp4");
        write_file(&new_path, b"same");
        let provisional = db
            .insert_file(new_path.to_str().unwrap(), 4, None)
            .unwrap();
        db.update_file_phash(provisional, "abcdabcdabcdabcd")
            .unwrap();

        let survivor = db.absorb_provisional_into_missing(provisional).unwrap();
        assert_eq!(survivor, Some(missing_id));
        assert!(db.get_file_by_id(provisional).is_err());
        let row = db.get_file_by_id(missing_id).unwrap();
        assert_eq!(row.status, file_status::ready);
        assert_eq!(row.rating, Some(3));
        assert!(row.play_count >= 1);
        assert_eq!(db.get_file_tags(missing_id).unwrap().len(), 1);
        let title = db.get_field_provenance(missing_id, "title").unwrap().unwrap();
        assert!(title.locked);
        assert_eq!(
            normalize_db_path(&row.path),
            normalize_db_path(new_path.to_str().unwrap())
        );
    }

    /// Files are marked missing at the end of a scan, after the new names are hashed
    #[test]
    fn a_file_renamed_outside_the_app_keeps_its_row() {
        use crate::scanner::{write_phashes, PhashApplyOutcome};
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let hash = "abcdabcdabcdabcd";
        let (old, new) = (tmp.path().join("old.mp4"), tmp.path().join("new.mp4"));
        write_file(&old, b"same");
        let known = db.insert_file(old.to_str().unwrap(), 4, Some(hash.into())).unwrap();
        db.set_file_rating(known, Some(5)).unwrap();

        // Both on disk: a real second copy is still dropped
        write_file(&new, b"same");
        let copy = db.insert_file(new.to_str().unwrap(), 4, None).unwrap();
        let out = write_phashes(&db, &[(copy, Some(hash.into()))], None, 4).unwrap();
        assert!(matches!(out[0].1, PhashApplyOutcome::SkippedDuplicate { .. }));

        // A move of our own is under way: the old path is gone for a moment
        fs::remove_file(&old).unwrap();
        db.set_pending_move_to(known, new.to_str().unwrap(), None).unwrap();
        let moving = db.insert_file(new.to_str().unwrap(), 4, None).unwrap();
        db.update_file_phash(moving, hash).unwrap();
        assert_eq!(db.absorb_provisional_into_missing(moving).unwrap(), None);
        assert_eq!(db.get_file_by_id(known).unwrap().status, file_status::ready);
        db.clear_pending_move_to(known).unwrap();
        db.delete_file_record(moving).unwrap();

        let renamed = db.insert_file(new.to_str().unwrap(), 4, None).unwrap();
        write_phashes(&db, &[(renamed, Some(hash.into()))], None, 4).unwrap();
        let row = db.get_file_by_id(known).unwrap();
        assert_eq!(normalize_db_path(&row.path), normalize_db_path(new.to_str().unwrap()));
        assert_eq!((row.status.as_str(), row.rating), (file_status::ready, Some(5)));
        assert_eq!(db.count_files().unwrap(), 1);
    }

    #[test]
    fn absorb_refuses_provisional_with_personal_data_metadata_or_organized() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let old = tmp.path().join("gone.mp4");
        write_file(&old, b"body");
        let missing_id = db
            .insert_file(old.to_str().unwrap(), 4, Some("ffffeeeeffffeeee".into()))
            .unwrap();
        db.update_file_status(missing_id, file_status::missing)
            .unwrap();
        fs::remove_file(&old).unwrap();

        // Rated provisional
        let p1 = tmp.path().join("p1.mp4");
        write_file(&p1, b"body");
        let rated = db.insert_file(p1.to_str().unwrap(), 4, None).unwrap();
        db.update_file_phash(rated, "ffffeeeeffffeeee").unwrap();
        db.set_file_rating(rated, Some(2)).unwrap();
        assert_eq!(db.absorb_provisional_into_missing(rated).unwrap(), None);
        assert!(db.get_file_by_id(rated).is_ok());

        // Metadata provisional
        let p2 = tmp.path().join("p2.mp4");
        write_file(&p2, b"body");
        let meta = db.insert_file(p2.to_str().unwrap(), 4, None).unwrap();
        db.update_file_phash(meta, "ffffeeeeffffeeee").unwrap();
        db.set_cover_image(meta, "/tmp/c.jpg").unwrap();
        assert_eq!(db.absorb_provisional_into_missing(meta).unwrap(), None);

        // Organized provisional
        let p3 = tmp.path().join("p3.mp4");
        write_file(&p3, b"body");
        let org = db.insert_file(p3.to_str().unwrap(), 4, None).unwrap();
        db.update_file_phash(org, "ffffeeeeffffeeee").unwrap();
        db.mark_file_organized(org).unwrap();
        assert_eq!(db.absorb_provisional_into_missing(org).unwrap(), None);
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
        assert!(flags.metadata);
        assert!(!flags.rating);
    }

    #[test]
    fn cleanup_survives_path_collision_occupant_fk() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let gone = tmp.path().join("gone.mp4");
        let live = tmp.path().join("live.mp4");
        write_file(&gone, b"gone");
        write_file(&live, b"live");
        let gone_id = db.insert_file(gone.to_str().unwrap(), 4, None).unwrap();
        let live_id = db.insert_file(live.to_str().unwrap(), 4, None).unwrap();
        db.mark_path_collision_atomic(live_id, live.to_str().unwrap(), Some(gone_id))
            .unwrap();
        fs::remove_file(&gone).unwrap();

        let result = cleanup_missing_files(
            &db,
            tmp.path(),
            &MissingCleanupOptions {
                delete_orphan_cache: false,
                delete_rows_without_personal_data: true,
            },
        )
        .unwrap();
        // Either deleted successfully after clearing FK, or skipped — must not panic/abort
        assert!(result.deleted_row_count <= 1);
        assert!(db.get_file_by_id(live_id).is_ok());
    }

    const HASH: &str = "abcdabcdabcdabcd";

    /// Every folder in one of this name is taken for a disk
    #[allow(non_upper_case_globals)]
    pub(crate) const volumes_dir: &str = "idam-volumes";

    /// A file that was just found, hashed like the scan and the watcher do it
    fn found(db: &Database, path: &Path) -> (i64, crate::scanner::PhashApplyOutcome) {
        let size = fs::metadata(path).unwrap().len();
        let id = db.insert_file(path.to_str().unwrap(), size, None).unwrap();
        let hashes = [(id, Some(HASH.to_string()))];
        (id, crate::scanner::write_phashes(db, &hashes, None, 4).unwrap()[0].1.clone())
    }

    #[test]
    fn a_file_that_returns_after_a_copy_took_its_row_is_shown_as_a_duplicate() {
        use crate::scanner::PhashApplyOutcome;
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let (drive, away) = (tmp.path().join("DriveA"), tmp.path().join("unplugged"));
        let original = drive.join("lib").join("a.mp4");
        write_file(&original, b"same");
        let id = db.insert_file(original.to_str().unwrap(), 4, Some(HASH.into())).unwrap();
        db.set_file_rating(id, Some(5)).unwrap();
        db.remember_watched(drive.to_str().unwrap(), 0, "folder").unwrap();

        fs::rename(&drive, &away).unwrap();
        let backup = tmp.path().join("backup").join("a.mp4");
        write_file(&backup, b"same");
        found(&db, &backup);
        let row = db.get_file_by_id(id).unwrap();
        assert_eq!(row.path, normalize_db_path(backup.to_str().unwrap()));
        assert_eq!((row.status.as_str(), row.rating), (file_status::ready, Some(5)));
        assert_eq!(db.count_files().unwrap(), 1);

        fs::rename(&away, &drive).unwrap();
        let (returned, outcome) = found(&db, &original);
        let suspected = PhashApplyOutcome::SuspectedDuplicate { keeper_id: id, distance: 0 };
        assert_eq!(outcome, suspected);
        let row = db.get_file_by_id(returned).unwrap();
        assert_eq!(row.status, file_status::suspected_duplicate);

        // Any other copy is still dropped
        let copy = tmp.path().join("copy.mp4");
        write_file(&copy, b"same");
        assert!(matches!(found(&db, &copy).1, PhashApplyOutcome::SkippedDuplicate { .. }));
    }

    /// Nothing is away, so a backup is no original that returns
    #[test]
    fn a_backup_is_still_dropped_after_the_library_folder_was_renamed() {
        use crate::scanner::PhashApplyOutcome;
        // The disk has a name of its own or not, and the folder is watched or not
        for (volumes, is_watched) in [("plain", true), (volumes_dir, true), (volumes_dir, false)] {
            let tmp = TempDir::new().unwrap();
            let db = open_db(tmp.path());
            let disk = tmp.path().join(volumes).join("disk");
            let (old, new) = (disk.join("Videos"), disk.join("Movies"));
            write_file(&old.join("ABC/ABC.mp4"), b"same");
            if is_watched {
                db.remember_watched(old.to_str().unwrap(), 0, "folder").unwrap();
            }
            let (id, _) = found(&db, &old.join("ABC/ABC.mp4"));
            fs::rename(&old, &new).unwrap();
            assert_eq!(found(&db, &new.join("ABC/ABC.mp4")).1, PhashApplyOutcome::Written);
            let row = db.get_file_by_id(id).unwrap();
            assert!(Path::new(&row.path).exists(), "linked again: {}", row.path);

            let backup = tmp.path().join(volumes).join("backup/Videos/ABC/ABC.mp4");
            write_file(&backup, b"same");
            let outcome = found(&db, &backup).1;
            let dropped = matches!(outcome, PhashApplyOutcome::SkippedDuplicate { .. });
            assert!(dropped, "{volumes} {is_watched}: {outcome:?}");
        }
    }

    #[test]
    fn only_a_file_that_may_be_on_an_absent_disk_may_return() {
        let tmp = TempDir::new().unwrap();
        let volumes = tmp.path().join(volumes_dir);
        let at = |path: &str| volumes.join(path).to_str().unwrap().to_string();
        write_file(Path::new(&at("D/copies/a.mp4")), b"same");
        write_file(Path::new(&at("D/Movies/ABC/a.mp4")), b"same");
        for (old, new, expected) in [
            ("C/Videos/ABC/a.mp4", "D/copies/a.mp4", true),
            ("C/Videos/ABC/a.mp4", "D/Movies/ABC/a.mp4", true),
            // Another disk has the name now, or the folder was renamed
            ("D/Videos/ABC/a.mp4", "D/copies/a.mp4", true),
            ("D/Videos/ABC/a.mp4", "D/Movies/ABC/a.mp4", false),
            ("D/Movies/XYZ/a.mp4", "D/Movies/ABC/a.mp4", false),
            // The folder got another name and another place at once
            ("D/Media/Videos/ABC/a.mp4", "D/Movies/ABC/a.mp4", false),
            ("D/Videos/Actor/ABC/a.mp4", "D/Movies/ABC/a.mp4", false),
        ] {
            assert_eq!(may_return(&at(old), &at(new), &[]), expected, "{old} {new}");
            let library = Path::new(&at(old)).ancestors().nth(2).unwrap().to_path_buf();
            assert_eq!(may_return(&at(old), &at(new), &[library]), expected, "{old} {new}");
        }
        // A disk mounted at a place of the user's own is gone together with the watched folder
        let nas = tmp.path().join("nas").join("Videos");
        let old = nas.join("Actor/ABC/a.mp4");
        let new = tmp.path().join("Movies/ABC/a.mp4");
        write_file(&new, b"same");
        // Windows has a letter in every path, so there it looks like a folder of that drive
        let expected = cfg!(not(windows));
        assert_eq!(may_return(old.to_str().unwrap(), new.to_str().unwrap(), &[nas]), expected);
        #[cfg(target_os = "linux")]
        if !same_disk(Path::new("/dev/shm"), Path::new("/proc")) {
            assert!(may_return("/dev/shm/no such file.mp4", "/proc/version", &[]));
        }
    }

    #[test]
    fn a_library_on_a_drive_with_another_letter_is_linked_again() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let drives = ["DriveD", "DriveE", "DriveD"].map(|name| tmp.path().join(name));
        write_file(&drives[0].join("a.mp4"), b"same");
        let path = drives[0].join("a.mp4");
        let id = db.insert_file(path.to_str().unwrap(), 4, Some(HASH.into())).unwrap();
        db.set_file_rating(id, Some(5)).unwrap();
        for step in drives.windows(2) {
            fs::rename(&step[0], &step[1]).unwrap();
            let path = step[1].join("a.mp4");
            let (_, outcome) = found(&db, &path);
            assert_eq!(outcome, crate::scanner::PhashApplyOutcome::Written);
            let row = db.get_file_by_id(id).unwrap();
            assert_eq!(row.path, normalize_db_path(path.to_str().unwrap()));
            assert_eq!((row.status.as_str(), row.rating), (file_status::ready, Some(5)));
            assert_eq!(db.count_files().unwrap(), 1);
        }
    }

    /// The drive came back, but it is mounted under another name
    #[test]
    fn a_returning_file_is_recognized_when_its_drive_has_another_name() {
        for (old, new, same) in [
            ("D:/lib/a.mp4", "F:/lib/a.mp4", true),
            ("D:\\a.mp4", "F:\\a.mp4", true),
            ("Z:\\lib\\a.mp4", "\\\\nas\\video\\lib\\a.mp4", true),
            ("Z:/a.mp4", "//nas/video/a.mp4", true),
            ("Z:/lib/a.mp4", "//nas/all/video/lib/a.mp4", true),
            ("/Volumes/NAS/lib/a.mp4", "/Volumes/NAS-1/lib/a.mp4", true),
            ("/Volumes/NAS/a.mp4", "/Volumes/NAS-1/a.mp4", true),
            ("/run/media/me/Disk/a.mp4", "/mnt/disk/a.mp4", true),
            ("D:/lib/a.mp4", "D:/lib/b.mp4", false),
            ("D:/lib/a.mp4", "D:/copies/a.mp4", false),
            ("D:/lib/a.mp4", "F:/a.mp4", false),
            ("/home/me/a.mp4", "/a.mp4", false),
        ] {
            assert_eq!(may_be_same_place(old, new), same, "{old} {new}");
            assert_eq!(may_be_same_place(new, old), same, "{new} {old}");
        }
    }

    #[test]
    fn only_the_same_content_is_a_returning_file() {
        let tmp = TempDir::new().unwrap();
        let db = open_db(tmp.path());
        let add = "INSERT INTO RelinkedPaths (path, size, phash) VALUES ('/lib/a.mp4', 4, ?1)";
        db.conn.execute(add, [HASH]).unwrap();
        for (size, hash, known) in [
            (4, HASH.to_uppercase(), true),
            (5, HASH.to_string(), false),
            (4, "1".repeat(16), false),
        ] {
            let id = db.insert_file("/disk/lib/a.mp4", size, Some(hash)).unwrap();
            let row = db.get_file_by_id(id).unwrap();
            assert_eq!(db.was_relinked_from(&row).unwrap(), known, "{row:?}");
            db.delete_file_record(id).unwrap();
        }
    }

    #[test]
    fn a_deleted_folder_is_not_an_unplugged_drive() {
        let tmp = TempDir::new().unwrap();
        let drive = tmp.path().join("DriveA");
        let file = drive.join("lib").join("ABC").join("ABC.mp4");
        fs::create_dir_all(&drive).unwrap();
        let offline = |path: &str| DriveCheck::new(vec![drive.clone()]).is_offline(path);
        assert!(!offline(file.to_str().unwrap()), "only its folders are gone");
        fs::remove_dir(&drive).unwrap();
        assert!(offline(file.to_str().unwrap()));
        assert!(!offline(tmp.path().join("other.mp4").to_str().unwrap()));
        #[cfg(target_os = "macos")]
        assert!(offline("/Volumes/no such drive/a.mp4"));
        #[cfg(target_os = "linux")]
        assert!(offline("/mnt/no such drive/a.mp4"));
        #[cfg(windows)]
        {
            let used = |letter: &char| Path::new(&format!("{letter}:\\")).exists();
            let free = ('D'..='Z').find(|letter| !used(letter)).unwrap();
            assert!(offline(&format!("{free}:\\lib\\a.mp4")));
            assert!(!offline("C:\\a.mp4"));
        }

        // One look for all files of a drive, until told that something changed
        let mut drives = DriveCheck::new(vec![drive.clone()]);
        assert!(drives.is_offline(file.to_str().unwrap()));
        fs::create_dir_all(&drive).unwrap();
        assert!(drives.is_offline(drive.join("b.mp4").to_str().unwrap()));
        drives.look_again(file.to_str().unwrap());
        assert!(!drives.is_offline(file.to_str().unwrap()));
    }

    /// Written by a version of the program from before the release
    #[test]
    fn an_unfinished_v23_is_completed() {
        let tmp = TempDir::new().unwrap();
        let steps = "DROP TRIGGER unfinished_files_au_path; DROP TABLE UnfinishedFiles;";
        open_db(tmp.path()).conn.execute_batch(steps).unwrap();
        let db = open_db(tmp.path());
        let id = db.insert_file("/v/a.mp4", 1, None).unwrap();
        db.conn.execute("INSERT INTO UnfinishedFiles VALUES (?1, 'created')", [id]).unwrap();
        db.heal_moved_path(id, "/v/a.mp4", "/v/b.mp4").unwrap();
        assert!(db.unfinished_files(&["/v".to_string()]).unwrap().is_empty());
    }

    #[test]
    fn upgrades_from_v22_and_keeps_files() {
        let tmp = TempDir::new().unwrap();
        let id = {
            let db = open_db(tmp.path());
            let id = db.insert_file("/v/keep.mp4", 1, Some(HASH.into())).unwrap();
            db.remember_watched("/v/left.mp4", 3, "left").unwrap();
            db.conn
                .execute_batch("DROP TRIGGER unfinished_files_au_path; DROP TABLE RelinkedPaths; DROP TABLE UnfinishedFiles; PRAGMA user_version = 22;")
                .unwrap();
            id
        };
        let db = open_db(tmp.path());
        let version = crate::database::current_schema_user_version();
        assert_eq!(db.read_user_version().unwrap(), version);
        let row = db.get_file_by_id(id).unwrap();
        assert_eq!((row.size, row.phash.as_deref()), (1, Some(HASH)));
        assert!(!db.was_relinked_from(&row).unwrap());
        assert!(db.unfinished_files(&["/v".to_string()]).unwrap().is_empty());
        let left: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM WatchSeen", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }
}
