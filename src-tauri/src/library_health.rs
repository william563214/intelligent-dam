//! Collection health report: each problem is a library query, so the count
//! always equals the list the user opens.

use crate::database::{Database, LibraryHealthKind, LibraryPendingKind, LibraryQuery};
use rusqlite::Result as SqliteResult;
use serde::{Deserialize, Serialize};

/// Longer side below this is under 720p (cropped widescreen still counts as 720p)
const LOW_QUALITY_LONG_SIDE: i64 = 1200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthItem {
    pub key: String,
    pub count: u64,
    pub query: LibraryQuery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub total: u64,
    pub items: Vec<HealthItem>,
}

impl Database {
    pub fn health_report(&self) -> SqliteResult<HealthReport> {
        let health = |kind| LibraryQuery {
            health: Some(kind),
            ..Default::default()
        };
        let pending = |kind| LibraryQuery {
            pending_kind: Some(kind),
            ..Default::default()
        };
        let low_quality = LibraryQuery {
            max_long_side: Some(LOW_QUALITY_LONG_SIDE),
            ..Default::default()
        };
        let items = [
            ("missingCover", health(LibraryHealthKind::MissingCover)),
            ("missingDetails", health(LibraryHealthKind::MissingDetails)),
            ("missingPreview", health(LibraryHealthKind::MissingPreview)),
            ("lowQuality", low_quality),
            ("unreadable", health(LibraryHealthKind::Unreadable)),
            ("missingFile", pending(LibraryPendingKind::Missing)),
            ("suspectedDuplicate", pending(LibraryPendingKind::SuspectedDuplicate)),
        ];
        Ok(HealthReport {
            total: self.count_library(&LibraryQuery::default())?,
            items: items
                .into_iter()
                .map(|(key, query)| {
                    Ok(HealthItem {
                        key: key.into(),
                        count: self.count_library(&query)?,
                        query,
                    })
                })
                .collect::<SqliteResult<_>>()?,
        })
    }

    fn count_library(&self, query: &LibraryQuery) -> SqliteResult<u64> {
        let one = LibraryQuery {
            page_size: Some(1),
            ..query.clone()
        };
        Ok(self.query_library(&one)?.total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{FileMediaInfoUpdate, Metadata};

    #[test]
    fn counts_match_the_lists_they_open() {
        let db = Database::new(":memory:").unwrap();
        let good = db.insert_file("/v/good.mp4", 1, None).unwrap();
        let broken = db.insert_file("/v/broken.mp4", 1, None).unwrap();
        let small = db.insert_file("/v/small.mp4", 1, None).unwrap();
        let gone = db.insert_file("/v/gone.mp4", 1, None).unwrap();
        db.update_file_status(gone, "missing").unwrap();
        let media = |width: Option<i32>, codec: Option<&str>| FileMediaInfoUpdate {
            width,
            height: width,
            video_codec: codec.map(str::to_string),
            media_probed_mtime: Some(1),
            ..Default::default()
        };
        db.update_file_media_info(good, &media(Some(1920), Some("h264"))).unwrap();
        db.update_file_media_info(small, &media(Some(640), Some("h264"))).unwrap();
        db.update_file_media_info(broken, &media(None, None)).unwrap();
        db.update_metadata(&Metadata {
            file_id: good,
            title: Some("T".into()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: Some("/c.jpg".into()),
            sprite_sheet_path: Some("/s.jpg".into()),
            source_type: None,
        })
        .unwrap();

        let report = db.health_report().unwrap();
        assert_eq!(report.total, 4);
        let ids = |key: &str| {
            let item = report.items.iter().find(|i| i.key == key).unwrap();
            let mut ids = db.list_filtered_file_ids(&item.query).unwrap();
            ids.sort_unstable();
            assert_eq!(item.count, ids.len() as u64, "{key}");
            ids
        };
        for key in ["missingCover", "missingDetails", "missingPreview"] {
            assert_eq!(ids(key), vec![broken, small], "{key}");
        }
        assert_eq!(ids("lowQuality"), vec![small]);
        assert_eq!(ids("unreadable"), vec![broken]);
        assert_eq!(ids("missingFile"), vec![gone]);
        assert!(ids("suspectedDuplicate").is_empty());
    }
}
