//! Studio name case-folding for organize paths and library filters (#128)
//!
//! Path / filter compare key is trim → sanitize_segment → NFKC → lowercase so
//! metadata spellings with `/` `:` etc match on-disk folder names
//! Display and Metadata.studio keep original spelling
//! Canonical folder / filter labels prefer existing target-root dirs then DB
//! majority spelling then first occurrence in the batch

use crate::path_template::sanitize_segment;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// Unicode-aware compare key without path sanitize (tags / actors / ADR 0002)
pub fn studio_compare_key(name: &str) -> String {
    let trimmed = name.trim();
    let nfkc: String = trimmed.nfkc().collect();
    nfkc.to_lowercase()
}

/// Fold key for studio path segments and library studio filters (#128)
/// Sanitize first so `Studio:X` matches folder `Studio_X`
pub fn studio_segment_compare_key(name: &str) -> String {
    studio_compare_key(&sanitize_segment(name))
}

/// Merge TRIM studio spellings by sanitize+case-fold key
///
/// Display pick order within a key group
/// 1 highest row count
/// 2 lexicographically smallest raw spelling (stable tie-break)
pub fn merge_studio_spellings(
    rows: impl IntoIterator<Item = (String, u64)>,
) -> Vec<(String, u64)> {
    let mut out: Vec<_> = group_studio_spellings(rows).into_iter().collect();
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out.into_iter()
        .map(|(_, (display, _, total))| (display, total))
        .collect()
}

/// key -> (display, count of display, total count)
fn group_studio_spellings(
    rows: impl IntoIterator<Item = (String, u64)>,
) -> HashMap<String, (String, u64, u64)> {
    let mut groups: HashMap<String, (String, u64, u64)> = HashMap::new();
    for (raw, count) in rows {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = studio_segment_compare_key(trimmed);
        match groups.get_mut(&key) {
            Some((display, display_count, total)) => {
                *total = total.saturating_add(count);
                if count > *display_count
                    || (count == *display_count && trimmed < display.as_str())
                {
                    *display = trimmed.to_string();
                    *display_count = count;
                }
            }
            None => {
                groups.insert(key, (trimmed.to_string(), count, count));
            }
        }
    }
    groups
}

/// Build segment-compare-key → canonical display map from (spelling count) rows
pub fn studio_canonical_map_from_rows(
    rows: impl IntoIterator<Item = (String, u64)>,
) -> HashMap<String, String> {
    group_studio_spellings(rows)
        .into_iter()
        .map(|(key, (display, _, _))| (key, display))
        .collect()
}

/// Existing directories under `base_dir` by the key of their name
///
/// Only scans the **first level** of `base_dir` (typically
/// `organize_base_dir_for(source)`). Does not walk static prefixes that may
/// appear before `{{studio}}` in an absolute or nested template
fn studio_dirs(base_dir: &Path) -> HashMap<String, String> {
    crate::file_open::asking_disk();
    let mut found: HashMap<String, String> = HashMap::new();
    for entry in fs::read_dir(base_dir).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Stable pick when multiple dirs collide only on case-sensitive volumes
        let key = studio_segment_compare_key(&name);
        if key.is_empty() {
            continue;
        }
        let kept = found.entry(key).or_insert_with(|| name.clone());
        if name < *kept {
            *kept = name;
        }
    }
    found
}

/// Studio spellings of the library and of the output folders, read once for a whole batch
#[derive(Default)]
pub struct StudioNames {
    library: Option<HashMap<String, String>>,
    folders: HashMap<PathBuf, HashMap<String, String>>,
}

impl StudioNames {
    /// The library's spelling per compare key; `load` runs the first time only
    pub fn library(
        &mut self,
        load: impl FnOnce() -> HashMap<String, String>,
    ) -> &HashMap<String, String> {
        self.library.get_or_insert_with(load)
    }

    /// Resolve the studio display string used for `{{studio}}` path segments
    ///
    /// Priority
    /// 1 existing folder under organize base_dir (first level only see [`studio_dirs`])
    /// 2 DB canonical spelling for the compare key
    /// 3 current metadata spelling
    ///
    /// Empty / missing studio returns None so callers keep the Unknown placeholder
    pub fn resolve(&mut self, raw_studio: Option<&str>, base_dir: &Path) -> Option<String> {
        let display = raw_studio.map(str::trim).filter(|s| !s.is_empty())?;
        let key = studio_segment_compare_key(display);
        if !self.folders.contains_key(base_dir) {
            self.folders.insert(base_dir.to_path_buf(), studio_dirs(base_dir));
        }
        let found = self.folders[base_dir]
            .get(&key)
            .or_else(|| self.library.as_ref()?.get(&key));
        Some(found.map_or_else(|| display.to_string(), String::clone))
    }
}

/// True when `path` ends with `suffix` using segment case-fold for Normal parts
///
/// Used by `destination_equals_source` so `.../studio/x.mp4` matches relative
/// `Studio/x.mp4` on both case-sensitive and case-insensitive volumes (#128 B1)
pub fn path_ends_with_folded(path: &Path, suffix: &Path) -> bool {
    let path_comps: Vec<_> = path.components().collect();
    let suffix_comps: Vec<_> = suffix.components().collect();
    if suffix_comps.is_empty() || suffix_comps.len() > path_comps.len() {
        return false;
    }
    let start = path_comps.len() - suffix_comps.len();
    path_comps[start..]
        .iter()
        .zip(suffix_comps.iter())
        .all(|(a, b)| match (a, b) {
            (Component::Normal(an), Component::Normal(bn)) => {
                studio_segment_compare_key(&an.to_string_lossy())
                    == studio_segment_compare_key(&bn.to_string_lossy())
            }
            _ => a == b,
        })
}

/// [`StudioNames::resolve`] where the first file of a batch decides the spelling
/// for the rest of it
pub fn resolve_studio_display_name(
    raw_studio: Option<&str>,
    base_dir: &Path,
    names: &mut StudioNames,
    batch_canonical_by_key: &mut HashMap<String, String>,
) -> Option<String> {
    let raw = raw_studio.map(str::trim).filter(|s| !s.is_empty())?;
    let key = studio_segment_compare_key(raw);
    if let Some(existing) = batch_canonical_by_key.get(&key) {
        return Some(existing.clone());
    }
    let chosen = names.resolve(Some(raw), base_dir)?;
    batch_canonical_by_key.insert(key, chosen.clone());
    Some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn studios_match(a: &str, b: &str) -> bool {
        studio_segment_compare_key(a) == studio_segment_compare_key(b)
    }

    fn unique_temp(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = env::temp_dir().join(format!("idam-studio-fold-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn studio_compare_key_folds_case_and_width() {
        assert_eq!(studio_compare_key("Studio"), studio_compare_key("studio"));
        assert_eq!(studio_compare_key("STUDIO"), studio_compare_key("studio"));
        assert_eq!(studio_compare_key("  Foo "), studio_compare_key("foo"));
        assert_eq!(studio_compare_key("ＡＢＣ"), studio_compare_key("abc"));
    }

    #[test]
    fn studio_segment_compare_key_sanitizes_before_fold() {
        assert_eq!(
            studio_segment_compare_key("Studio:X"),
            studio_segment_compare_key("Studio_X")
        );
        assert_eq!(
            studio_segment_compare_key("A/B"),
            studio_segment_compare_key("A_B")
        );
    }

    #[test]
    fn merge_studio_spellings_prefers_majority_then_lexicographic() {
        let merged = merge_studio_spellings([
            ("studio".into(), 1),
            ("Studio".into(), 3),
            ("STUDIO".into(), 2),
            ("Other".into(), 1),
        ]);
        assert_eq!(merged.len(), 2);
        let studio = merged
            .iter()
            .find(|(n, _)| studios_match(n, "studio"))
            .expect("studio group");
        assert_eq!(studio.0, "Studio");
        assert_eq!(studio.1, 6);
    }

    #[test]
    fn path_ends_with_folded_matches_studio_case_variants() {
        let path = Path::new("/inbox/studio/clip.mp4");
        let suffix = Path::new("Studio/clip.mp4");
        assert!(path_ends_with_folded(path, suffix));
        assert!(!path_ends_with_folded(path, Path::new("Other/clip.mp4")));
    }

    #[test]
    fn studio_dirs_picks_lexicographically_smallest() {
        let root = unique_temp("multi-dir");
        fs::create_dir_all(root.join("studio")).expect("mkdir studio");
        // On case-insensitive volumes this may not create a second entry
        let _ = fs::create_dir_all(root.join("Studio"));
        let mut names: Vec<String> = fs::read_dir(&root)
            .expect("read")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        let key = studio_segment_compare_key("studio");
        let found = studio_dirs(&root)[&key].clone();
        if names.len() >= 2 {
            assert_eq!(found, names[0], "lex-smallest among {names:?}");
        } else {
            assert_eq!(found, names[0]);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_prefers_existing_dir_then_db_then_first() {
        let root = unique_temp("resolve");
        fs::create_dir_all(root.join("Studio")).expect("mkdir Studio");

        let mut batch = HashMap::new();
        let mut names = StudioNames::default();
        names.library(|| {
            HashMap::from([(studio_segment_compare_key("studio"), "STUDIO".to_string())])
        });

        let from_disk = resolve_studio_display_name(
            Some("studio"),
            &root,
            &mut names,
            &mut batch,
        )
        .expect("resolved");
        assert_eq!(from_disk, "Studio");

        // Batch sticky even if we clear disk preference path
        let again = resolve_studio_display_name(
            Some("STUDIO"),
            &root,
            &mut names,
            &mut batch,
        )
        .expect("batch");
        assert_eq!(again, "Studio");

        let root2 = unique_temp("resolve-db");
        let mut batch2 = HashMap::new();
        let from_db = resolve_studio_display_name(
            Some("studio"),
            &root2,
            &mut names,
            &mut batch2,
        )
        .expect("db");
        assert_eq!(from_db, "STUDIO");

        let root3 = unique_temp("resolve-first");
        let mut batch3 = HashMap::new();
        let mut empty_db = StudioNames::default();
        let first = resolve_studio_display_name(
            Some("sTuDiO"),
            &root3,
            &mut empty_db,
            &mut batch3,
        )
        .expect("first");
        assert_eq!(first, "sTuDiO");
        let second = resolve_studio_display_name(
            Some("STUDIO"),
            &root3,
            &mut empty_db,
            &mut batch3,
        )
        .expect("second");
        assert_eq!(second, "sTuDiO");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
        let _ = fs::remove_dir_all(&root3);
    }

    /// A library of thousands of videos used to list the output folder once per video
    #[test]
    fn a_batch_reads_each_output_folder_and_the_library_once() {
        let root = unique_temp("once");
        fs::create_dir_all(root.join("Alpha")).expect("mkdir");
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = std::rc::Rc::clone(&asked);
        let mut names = StudioNames::default();
        let mut loads = 0;
        crate::file_open::disk_hook::during(
            move || count.set(count.get() + 1),
            || {
                for studio in ["alpha", "beta", "gamma", "ALPHA"] {
                    names.library(|| {
                        loads += 1;
                        HashMap::from([(studio_segment_compare_key("beta"), "BETA".into())])
                    });
                    names.resolve(Some(studio), &root);
                }
            },
        );
        assert_eq!((asked.get(), loads), (1, 1));
        assert_eq!(names.resolve(Some("alpha"), &root).as_deref(), Some("Alpha"));
        assert_eq!(names.resolve(Some("beta"), &root).as_deref(), Some("BETA"));
        assert_eq!(names.resolve(Some("  "), &root), None);
        let _ = fs::remove_dir_all(&root);
    }
}
