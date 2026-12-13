//! Studio name case-folding for organize paths and library filters (#128)
//!
//! Compare key is trim → NFKC → Unicode lowercase (same spirit as ADR 0002
//! collection keys). Display and Metadata.studio keep original spelling
//! Canonical folder / filter labels prefer existing target-root dirs then DB
//! majority spelling then first occurrence in the batch

use crate::path_template::sanitize_segment;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

/// Unicode-aware studio compare key (trim NFKC lowercase)
pub fn studio_compare_key(name: &str) -> String {
    let trimmed = name.trim();
    let nfkc: String = trimmed.nfkc().collect();
    nfkc.to_lowercase()
}

/// Fold key for a path segment after sanitize so disk names match template segments
pub fn studio_segment_compare_key(name: &str) -> String {
    studio_compare_key(&sanitize_segment(name))
}

/// Merge TRIM studio spellings by compare key
///
/// Display pick order within a key group
/// 1 highest row count
/// 2 lexicographically smallest raw spelling (stable tie-break)
pub fn merge_studio_spellings(
    rows: impl IntoIterator<Item = (String, u64)>,
) -> Vec<(String, u64)> {
    // key -> (display count_of_display total_count)
    let mut groups: HashMap<String, (String, u64, u64)> = HashMap::new();
    for (raw, count) in rows {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = studio_compare_key(trimmed);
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
    let mut out: Vec<(String, u64)> = groups
        .into_values()
        .map(|(display, _, total)| (display, total))
        .collect();
    out.sort_by(|a, b| {
        studio_compare_key(&a.0)
            .cmp(&studio_compare_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Build compare-key → canonical display map from (spelling count) rows
pub fn studio_canonical_map_from_rows(
    rows: impl IntoIterator<Item = (String, u64)>,
) -> HashMap<String, String> {
    merge_studio_spellings(rows)
        .into_iter()
        .map(|(display, _)| (studio_compare_key(&display), display))
        .collect()
}

/// Find an existing directory under `base_dir` whose sanitized name matches key
pub fn find_existing_studio_dir(base_dir: &Path, studio_key: &str) -> Option<String> {
    if studio_key.is_empty() || !base_dir.is_dir() {
        return None;
    }
    let entries = fs::read_dir(base_dir).ok()?;
    let mut matches: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let ok_dir = entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or(false);
        if !ok_dir {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if studio_segment_compare_key(name) == studio_key {
            matches.push(name.to_string());
        }
    }
    if matches.is_empty() {
        return None;
    }
    // Stable pick when multiple dirs collide only on case-sensitive volumes
    matches.sort();
    matches.into_iter().next()
}

/// Resolve the studio display string used for `{{studio}}` path segments
///
/// Priority
/// 1 already chosen in this batch map
/// 2 existing folder under organize base_dir
/// 3 DB canonical spelling for the compare key
/// 4 current metadata spelling (first occurrence)
///
/// Empty / missing studio returns None so callers keep the Unknown placeholder
pub fn resolve_studio_display_name(
    raw_studio: Option<&str>,
    base_dir: &Path,
    db_canonical_by_key: &HashMap<String, String>,
    batch_canonical_by_key: &mut HashMap<String, String>,
) -> Option<String> {
    let display = raw_studio.map(str::trim).filter(|s| !s.is_empty())?;
    let key = studio_compare_key(display);

    if let Some(existing) = batch_canonical_by_key.get(&key) {
        return Some(existing.clone());
    }

    if let Some(dir_name) = find_existing_studio_dir(base_dir, &key) {
        batch_canonical_by_key.insert(key, dir_name.clone());
        return Some(dir_name);
    }

    if let Some(db_name) = db_canonical_by_key.get(&key) {
        let chosen = db_name.clone();
        batch_canonical_by_key.insert(key, chosen.clone());
        return Some(chosen);
    }

    let chosen = display.to_string();
    batch_canonical_by_key.insert(key, chosen.clone());
    Some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn studios_match(a: &str, b: &str) -> bool {
        studio_compare_key(a) == studio_compare_key(b)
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
    fn resolve_prefers_existing_dir_then_db_then_first() {
        let root = unique_temp("resolve");
        fs::create_dir_all(root.join("Studio")).expect("mkdir Studio");

        let mut batch = HashMap::new();
        let db_map = HashMap::from([(studio_compare_key("studio"), "STUDIO".to_string())]);

        let from_disk = resolve_studio_display_name(
            Some("studio"),
            &root,
            &db_map,
            &mut batch,
        )
        .expect("resolved");
        assert_eq!(from_disk, "Studio");

        // Batch sticky even if we clear disk preference path
        let again = resolve_studio_display_name(
            Some("STUDIO"),
            &root,
            &db_map,
            &mut batch,
        )
        .expect("batch");
        assert_eq!(again, "Studio");

        let root2 = unique_temp("resolve-db");
        let mut batch2 = HashMap::new();
        let from_db = resolve_studio_display_name(
            Some("studio"),
            &root2,
            &db_map,
            &mut batch2,
        )
        .expect("db");
        assert_eq!(from_db, "STUDIO");

        let root3 = unique_temp("resolve-first");
        let mut batch3 = HashMap::new();
        let empty_db = HashMap::new();
        let first = resolve_studio_display_name(
            Some("sTuDiO"),
            &root3,
            &empty_db,
            &mut batch3,
        )
        .expect("first");
        assert_eq!(first, "sTuDiO");
        let second = resolve_studio_display_name(
            Some("STUDIO"),
            &root3,
            &empty_db,
            &mut batch3,
        )
        .expect("second");
        assert_eq!(second, "sTuDiO");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
        let _ = fs::remove_dir_all(&root3);
    }
}
