//! Play wall: every file of a library query as one cover per release, with its
//! parts and versions grouped by number (#83)

use crate::database::{Database, LibraryQuery};
use crate::file_status;
use crate::number_rules::{NumberFinder, NumberRule};
use crate::path_template::extract_part;
use rusqlite::Result as SqliteResult;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WallVersion {
    pub file_id: i64,
    pub file_name: String,
    /// `CD1` style marker as written in the file name
    pub part: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WallItem {
    pub number: Option<String>,
    pub title: String,
    pub cover_image: Option<String>,
    /// Parts in playing order, best resolution first within a part
    pub versions: Vec<WallVersion>,
}

struct WallFile {
    id: i64,
    path: String,
    width: Option<i64>,
    height: Option<i64>,
    title: Option<String>,
    cover_image: Option<String>,
}

/// File name without folders; stored paths may come from either platform
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

fn part_index(part: &Option<String>) -> u32 {
    part.as_deref()
        .map(|p| p.chars().filter(char::is_ascii_digit).collect::<String>())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

impl Database {
    /// All files of `query` in its sort order, ignoring pagination
    pub fn play_wall(
        &self,
        query: &LibraryQuery,
        rules: &[NumberRule],
    ) -> SqliteResult<Vec<WallItem>> {
        let ids = self.list_filtered_file_ids(query)?;
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.path, f.width, f.height, m.title, m.cover_image
             FROM Files f LEFT JOIN Metadata m ON m.file_id = f.id
             WHERE IFNULL(f.status, '') <> ?1",
        )?;
        let mut files = stmt
            .query_map([file_status::missing], |row| {
                let file = WallFile {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    width: row.get(2)?,
                    height: row.get(3)?,
                    title: row.get(4)?,
                    cover_image: row.get(5)?,
                };
                Ok((file.id, file))
            })?
            .collect::<SqliteResult<HashMap<i64, WallFile>>>()?;

        let finder = NumberFinder::new(rules);
        let mut groups: Vec<(Option<String>, Vec<WallFile>)> = Vec::new();
        let mut by_number: HashMap<String, usize> = HashMap::new();
        for id in ids {
            let Some(file) = files.remove(&id) else {
                continue;
            };
            let number = finder.find(file_stem(&file.path)).map(|m| m.number);
            match number.as_ref().and_then(|n| by_number.get(n)) {
                Some(index) => groups[*index].1.push(file),
                None => {
                    if let Some(number) = &number {
                        by_number.insert(number.clone(), groups.len());
                    }
                    groups.push((number, vec![file]));
                }
            }
        }

        let filled = |text: &Option<String>| {
            text.as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        Ok(groups
            .into_iter()
            .map(|(number, files)| {
                let title = files
                    .iter()
                    .find_map(|f| filled(&f.title))
                    .unwrap_or_else(|| file_name(&files[0].path).to_string());
                let cover_image = files.iter().find_map(|f| filled(&f.cover_image));
                let grouped = files.len() > 1;
                let mut versions: Vec<WallVersion> = files
                    .into_iter()
                    .map(|f| WallVersion {
                        file_id: f.id,
                        file_name: file_name(&f.path).to_string(),
                        part: grouped.then(|| extract_part(file_stem(&f.path))).flatten(),
                        width: f.width,
                        height: f.height,
                    })
                    .collect();
                versions.sort_by_key(|v| {
                    let long_side = v.width.max(v.height).unwrap_or(0);
                    (part_index(&v.part), -long_side, v.file_name.clone())
                });
                WallItem {
                    number,
                    title,
                    cover_image,
                    versions,
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{LibrarySortDir, LibrarySortField, Metadata};

    fn add(db: &Database, path: &str, title: Option<&str>, cover: Option<&str>, long: i64) -> i64 {
        let id = db.insert_file(path, 1, None).unwrap();
        db.conn
            .execute(
                "UPDATE Files SET width = ?1, height = 1 WHERE id = ?2",
                [long, id],
            )
            .unwrap();
        db.update_metadata(&Metadata {
            file_id: id,
            title: title.map(Into::into),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: cover.map(Into::into),
            sprite_sheet_path: None,
            source_type: Some("test".into()),
        })
        .unwrap();
        id
    }

    fn by_path() -> LibraryQuery {
        LibraryQuery {
            sort_by: Some(LibrarySortField::Path),
            sort_dir: Some(LibrarySortDir::Asc),
            page: Some(3),
            page_size: Some(1),
            ..Default::default()
        }
    }

    fn ids(item: &WallItem) -> Vec<i64> {
        item.versions.iter().map(|v| v.file_id).collect()
    }

    #[test]
    fn groups_parts_and_resolutions_by_number_in_playing_order() {
        let db = Database::new(":memory:").unwrap();
        let cd2 = add(&db, "/m/a/ABC-123-CD2.mp4", None, None, 1920);
        let cd1_low = add(
            &db,
            r"D:\v\abc123 cd1 low.mp4",
            Some("Title"),
            Some("/c.jpg"),
            1280,
        );
        let cd1 = add(&db, "/m/b/ABC-123-CD1.mp4", None, None, 1920);
        let other = add(&db, "/m/c/holiday.mp4", None, None, 640);
        let another = add(&db, "/m/c/holiday two.mp4", None, None, 640);

        let wall = db.play_wall(&by_path(), &[]).unwrap();
        assert_eq!(wall.len(), 3, "{wall:?}");
        assert_eq!(wall[0].number.as_deref(), Some("ABC-123"));
        assert_eq!(ids(&wall[0]), [cd1, cd1_low, cd2]);
        assert_eq!(wall[0].title, "Title");
        assert_eq!(wall[0].cover_image.as_deref(), Some("/c.jpg"));
        assert_eq!(wall[0].versions[1].file_name, "abc123 cd1 low.mp4");
        // Files without a number are never merged
        let rest: Vec<_> = wall[1..].iter().flat_map(ids).collect();
        assert_eq!(rest.len(), 2);
        assert!(rest.contains(&other) && rest.contains(&another));
        assert!(wall[1].title.starts_with("holiday"));
    }

    #[test]
    fn follows_the_filter_and_skips_missing_files() {
        let db = Database::new(":memory:").unwrap();
        let keep = add(&db, "/m/ABC-123.mp4", Some("Find me"), None, 1920);
        let gone = add(&db, "/m/ABC-123-CD2.mp4", Some("Find me"), None, 1920);
        add(&db, "/m/XYZ-999.mp4", Some("Other"), None, 1920);
        db.update_file_status(gone, file_status::missing).unwrap();
        let query = LibraryQuery {
            title_contains: Some("Find me".into()),
            ..Default::default()
        };
        let wall = db.play_wall(&query, &[]).unwrap();
        assert_eq!(wall.len(), 1);
        assert_eq!(ids(&wall[0]), [keep]);
    }

    #[test]
    fn custom_number_rules_apply() {
        let db = Database::new(":memory:").unwrap();
        add(&db, "/m/clip_9_a.mp4", None, None, 1);
        add(&db, "/m/clip_9_b.mp4", None, None, 1);
        let rules = [NumberRule {
            pattern: r"clip_(\d)".into(),
            format: "CLIP-$1".into(),
        }];
        assert_eq!(db.play_wall(&by_path(), &[]).unwrap().len(), 2);
        assert_eq!(db.play_wall(&by_path(), &rules).unwrap().len(), 1);
    }
}
