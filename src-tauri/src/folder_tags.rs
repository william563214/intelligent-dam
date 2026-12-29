//! Keep a user's own folder classification as tags when organize moves the file away
//!
//! `D:/Videos/戶外/海邊/a.mp4` (scan root `D:/Videos`) → tags 戶外 海邊

use crate::database::Database;
use crate::metadata_merge;
use crate::number_rules;
use crate::path_template;
use crate::settings::AppSettings;
use crate::studio_fold::studio_segment_compare_key as key;
use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;

/// Folder names between the scan root and the file that look like a classification
///
/// Empty once the file has been organized: its folders come from the template then.
/// `studios` is the library's `studio_canonical_map`, read once for a whole batch
pub fn folder_tag_names(
    db: &Database,
    file_id: i64,
    source: &Path,
    settings: &AppSettings,
    studios: &HashMap<String, String>,
) -> Result<Vec<String>> {
    if db.get_file_organized_at(file_id)?.is_some() {
        return Ok(Vec::new());
    }
    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let number = number_rules::extract_number(stem, &settings.number_rules);
    let studio = db.get_metadata(file_id)?.and_then(|m| m.studio);
    let actors: Vec<String> = db
        .get_file_tags(file_id)?
        .into_iter()
        .filter(|t| t.category.as_deref() == Some(metadata_merge::actor_category))
        .map(|t| key(&t.name))
        .collect();
    let names = folders_below_scan_root(source, &settings.scan_directories)
        .into_iter()
        .filter(|name| {
            let k = key(name);
            let generated = [key("Unknown"), key("undated"), key(stem)].contains(&k)
                || studio.as_deref().is_some_and(|s| key(s) == k)
                || studios.contains_key(&k)
                || actors.contains(&k);
            let release_folder =
                number.is_some()
                    && number_rules::extract_number(name, &settings.number_rules) == number;
            // Years / dates / counters are not a classification
            name.chars().any(char::is_alphabetic) && !generated && !release_folder
        })
        .collect::<Vec<_>>();
    Ok(metadata_merge::dedupe_preserve_order(&names))
}

/// Called right before the move so the folder names survive even a crash mid-move
pub fn tag_source_folders(
    db: &Database,
    file_id: i64,
    source: &Path,
    settings: &AppSettings,
    studios: &HashMap<String, String>,
) -> Result<()> {
    let names = folder_tag_names(db, file_id, source, settings, studios)?;
    if !names.is_empty() {
        db.add_folder_tags(file_id, &names)?;
    }
    Ok(())
}

fn folders_below_scan_root(source: &Path, scan_directories: &[String]) -> Vec<String> {
    let split = |p: &str| -> Vec<String> {
        path_template::normalize_db_path(p)
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let Some(parent) = source.parent().and_then(|p| p.to_str()) else {
        return Vec::new();
    };
    let folders = split(parent);
    let depth = scan_directories
        .iter()
        .map(|root| split(root))
        .filter(|root| {
            !root.is_empty()
                && root.len() <= folders.len()
                && root
                    .iter()
                    .zip(&folders)
                    .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
        })
        .map(|root| root.len())
        .max();
    depth.map_or_else(Vec::new, |d| folders[d..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Metadata;

    fn seeded(path: &str) -> (Database, i64, AppSettings) {
        let db = Database::new(":memory:").expect("db");
        let id = db.insert_file(path, 1, None).expect("insert");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("T".into()),
            studio: Some("StudioA".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".into()),
        })
        .expect("meta");
        let settings = AppSettings {
            scan_directories: vec!["/videos".into()],
            ..AppSettings::default()
        };
        (db, id, settings)
    }

    fn names_for(db: &Database, id: i64, path: &str, settings: &AppSettings) -> Result<Vec<String>> {
        let studios = db.studio_canonical_map()?;
        folder_tag_names(db, id, Path::new(path), settings, &studios)
    }

    #[test]
    fn only_classification_folders_become_tags() {
        for (path, expected) in [
            ("/videos/戶外/海邊/a.mp4", vec!["戶外", "海邊"]),
            ("/videos/a.mp4", vec![]),
            ("/elsewhere/戶外/a.mp4", vec![]),
            ("/videos/戶外/2026/2026-05/a.mp4", vec!["戶外"]),
            ("/videos/收藏/studioa/a.mp4", vec!["收藏"]),
            ("/videos/收藏/Unknown/a.mp4", vec!["收藏"]),
            ("/videos/收藏/ABC-123 HD/ABC-123.mp4", vec!["收藏"]),
        ] {
            let (db, id, settings) = seeded(path);
            assert_eq!(
                names_for(&db, id, path, &settings).expect(path),
                expected,
                "{path}"
            );
        }
    }

    #[test]
    fn release_folder_follows_custom_number_rules() {
        let path = "/videos/收藏/XQ 77 特典/xq77.mp4";
        let (db, id, mut settings) = seeded(path);
        settings.number_rules = vec![number_rules::NumberRule {
            pattern: r"(?i)(xq)\s?(\d{2})".into(),
            format: "$1-$2".into(),
        }];
        let names = names_for(&db, id, path, &settings).expect("names");
        assert_eq!(names, ["收藏"]);
    }

    #[test]
    fn organized_file_gets_no_folder_tags() {
        let path = "/videos/戶外/a.mp4";
        let (db, id, settings) = seeded(path);
        db.mark_file_organized(id).expect("mark");
        assert!(names_for(&db, id, path, &settings)
            .expect("names")
            .is_empty());
    }
}
