//! Taste profile: which actors, studios and tags the user likes, and unwatched
//! files that match (#79). Local ratings and play counts only, no network.

use crate::database::{Database, FileWithMetadata, LibraryQuery};
use crate::file_status;
use crate::metadata_merge::{actor_category, tag_category};
use crate::studio_fold::studio_segment_compare_key;
use rusqlite::{params, Result as SqliteResult};
use serde::Serialize;
use std::collections::HashMap;

/// Rated or played files needed before any result is shown
const MIN_SAMPLES: usize = 5;
/// Imaginary neutral files per name, so one five-star file cannot top the list
const NEUTRAL_FILES: f64 = 3.0;
/// Plays beyond this add nothing
const MAX_COUNTED_PLAYS: i64 = 3;
const TOP_NAMES: usize = 10;
const MAX_PICKS: usize = 20;
const MAX_PICKS_PER_ACTOR: usize = 3;
const MAX_REASONS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TasteKind {
    Actor,
    Studio,
    Tag,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteName {
    pub kind: TasteKind,
    pub name: String,
    pub played: usize,
    pub rated: usize,
    pub average_rating: Option<f64>,
    /// Lists every library file with this name
    pub query: LibraryQuery,
    #[serde(skip)]
    score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteReason {
    pub kind: TasteKind,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TastePick {
    pub file: FileWithMetadata,
    pub reasons: Vec<TasteReason>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteProfile {
    /// Files with a rating or at least one play
    pub samples: usize,
    pub required: usize,
    pub names: Vec<TasteName>,
    pub picks: Vec<TastePick>,
}

/// Tags and actors by tag id, studios by their case-folded spelling
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum NameKey {
    Actor(i64),
    Tag(i64),
    Studio(String),
}

struct TasteFile {
    id: i64,
    rating: Option<i64>,
    plays: i64,
    /// On disk and not waiting for a duplicate decision
    pickable: bool,
    names: Vec<NameKey>,
}

impl TasteFile {
    fn is_sample(&self) -> bool {
        self.rating.is_some() || self.plays > 0
    }

    /// 5 stars = 2, 3 stars = 0, 1 star = -2, plus up to 1 for plays
    fn liking(&self) -> f64 {
        let plays = self.plays.clamp(0, MAX_COUNTED_PLAYS) as f64 / MAX_COUNTED_PLAYS as f64;
        self.rating.map_or(0.0, |r| (r - 3) as f64) + plays
    }
}

impl Database {
    pub fn taste_profile(&self) -> SqliteResult<TasteProfile> {
        let (files, mut names) = self.load_taste_files()?;
        let mut rating_sums: HashMap<&NameKey, i64> = HashMap::new();
        let mut samples = 0;
        for file in files.iter().filter(|f| f.is_sample()) {
            samples += 1;
            for key in &file.names {
                let Some(name) = names.get_mut(key) else {
                    continue;
                };
                name.score += file.liking();
                name.played += usize::from(file.plays > 0);
                if let Some(rating) = file.rating {
                    name.rated += 1;
                    *rating_sums.entry(key).or_default() += rating;
                }
                name.samples += 1;
            }
        }
        let mut profile = TasteProfile {
            samples,
            required: MIN_SAMPLES,
            names: Vec::new(),
            picks: Vec::new(),
        };
        if samples < MIN_SAMPLES {
            return Ok(profile);
        }

        names.retain(|_, name| name.samples > 0);
        let names: HashMap<NameKey, TasteName> = names
            .into_iter()
            .map(|(key, name)| {
                let query = match &key {
                    NameKey::Actor(id) | NameKey::Tag(id) => LibraryQuery {
                        tag_ids: vec![*id],
                        ..Default::default()
                    },
                    NameKey::Studio(_) => LibraryQuery {
                        studio: Some(name.name.clone()),
                        ..Default::default()
                    },
                };
                let average_rating = rating_sums
                    .get(&key)
                    .map(|sum| *sum as f64 / name.rated as f64);
                let score = name.score / (name.samples as f64 + NEUTRAL_FILES);
                let name = TasteName {
                    kind: name.kind,
                    name: name.name,
                    played: name.played,
                    rated: name.rated,
                    average_rating,
                    query,
                    score,
                };
                (key, name)
            })
            .collect();

        for kind in [TasteKind::Actor, TasteKind::Studio, TasteKind::Tag] {
            let mut liked: Vec<&TasteName> = names
                .values()
                .filter(|n| n.kind == kind && n.score > 0.0)
                .collect();
            liked.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.name.cmp(&b.name)));
            profile
                .names
                .extend(liked.into_iter().take(TOP_NAMES).cloned());
        }
        profile.picks = self.taste_picks(&files, &names)?;
        Ok(profile)
    }

    fn taste_picks(
        &self,
        files: &[TasteFile],
        names: &HashMap<NameKey, TasteName>,
    ) -> SqliteResult<Vec<TastePick>> {
        let mut ranked: Vec<(f64, &TasteFile, Vec<&TasteName>)> = files
            .iter()
            .filter(|f| !f.is_sample() && f.pickable)
            .filter_map(|file| {
                let mut known: Vec<&TasteName> =
                    file.names.iter().filter_map(|key| names.get(key)).collect();
                // Averages, so a file does not win just by carrying many tags
                let average = |kind| {
                    let scores: Vec<f64> = known
                        .iter()
                        .filter(|n| n.kind == kind)
                        .map(|n| n.score)
                        .collect();
                    scores.iter().sum::<f64>() / scores.len().max(1) as f64
                };
                let score = average(TasteKind::Actor)
                    + average(TasteKind::Tag)
                    + average(TasteKind::Studio) / 2.0;
                known.retain(|n| n.score > 0.0);
                known.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.name.cmp(&b.name)));
                (score > 0.0).then_some((score, file, known))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.id.cmp(&a.1.id)));

        let mut per_actor: HashMap<i64, usize> = HashMap::new();
        let mut picks = Vec::new();
        for (_, file, liked) in ranked {
            let actors: Vec<i64> = file
                .names
                .iter()
                .filter_map(|key| match key {
                    NameKey::Actor(id) => Some(*id),
                    _ => None,
                })
                .collect();
            if actors
                .iter()
                .any(|id| per_actor.get(id).is_some_and(|n| *n >= MAX_PICKS_PER_ACTOR))
            {
                continue;
            }
            for id in actors {
                *per_actor.entry(id).or_default() += 1;
            }
            picks.push(TastePick {
                file: FileWithMetadata {
                    file: self.get_file_by_id(file.id)?,
                    metadata: self.get_metadata(file.id)?,
                    tags: self.get_file_tags(file.id)?,
                    source_ids: Vec::new(),
                    suspected_duplicate: None,
                    path_collision: None,
                    organized_at: self.get_file_organized_at(file.id)?,
                    metadata_merge_pending: self.file_has_metadata_merge_pending(file.id)?,
                    scrape_choice_pending: self.has_scrape_choice_pending(file.id)?,
                },
                reasons: liked
                    .into_iter()
                    .take(MAX_REASONS)
                    .map(|n| TasteReason {
                        kind: n.kind,
                        name: n.name.clone(),
                    })
                    .collect(),
            });
            if picks.len() == MAX_PICKS {
                break;
            }
        }
        Ok(picks)
    }

    fn load_taste_files(&self) -> SqliteResult<(Vec<TasteFile>, HashMap<NameKey, NameTotals>)> {
        let mut names: HashMap<NameKey, NameTotals> = HashMap::new();
        let mut by_file: HashMap<i64, Vec<NameKey>> = HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT ft.file_id, t.id, t.name, t.category FROM FileTags ft
             JOIN Tags t ON t.id = ft.tag_id WHERE t.category IN (?1, ?2)",
        )?;
        let mut rows = stmt.query(params![actor_category, tag_category])?;
        while let Some(row) = rows.next()? {
            let id = row.get(1)?;
            let (kind, key) = if row.get::<_, String>(3)? == actor_category {
                (TasteKind::Actor, NameKey::Actor(id))
            } else {
                (TasteKind::Tag, NameKey::Tag(id))
            };
            if !names.contains_key(&key) {
                names.insert(key.clone(), NameTotals::new(kind, row.get(2)?));
            }
            by_file.entry(row.get(0)?).or_default().push(key);
        }

        let studios = self.studio_canonical_map()?;
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.rating, f.play_count, f.status, TRIM(IFNULL(m.studio, ''))
             FROM Files f LEFT JOIN Metadata m ON m.file_id = f.id",
        )?;
        let mut rows = stmt.query([])?;
        let mut files = Vec::new();
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let mut keys = by_file.remove(&id).unwrap_or_default();
            let studio: String = row.get(4)?;
            if !studio.is_empty() {
                let folded = studio_segment_compare_key(&studio);
                let shown = studios.get(&folded).cloned().unwrap_or(studio);
                let key = NameKey::Studio(folded);
                names
                    .entry(key.clone())
                    .or_insert_with(|| NameTotals::new(TasteKind::Studio, shown));
                keys.push(key);
            }
            files.push(TasteFile {
                id,
                rating: row.get(1)?,
                plays: row.get(2)?,
                pickable: !matches!(
                    row.get::<_, Option<String>>(3)?.as_deref(),
                    Some(file_status::missing | file_status::suspected_duplicate)
                ),
                names: keys,
            });
        }
        Ok((files, names))
    }
}

struct NameTotals {
    kind: TasteKind,
    name: String,
    played: usize,
    rated: usize,
    samples: usize,
    score: f64,
}

impl NameTotals {
    fn new(kind: TasteKind, name: String) -> Self {
        Self {
            kind,
            name,
            played: 0,
            rated: 0,
            samples: 0,
            score: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Metadata;
    use crate::name_aliases::NameKind;

    fn open() -> Database {
        Database::new(":memory:").unwrap()
    }

    fn add(db: &Database, name: &str, studio: &str, actors: &[&str], tags: &[&str]) -> i64 {
        let id = db.insert_file(&format!("/m/{name}.mp4"), 1, None).unwrap();
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some(name.into()),
            studio: Some(studio.into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".into()),
        })
        .unwrap();
        for (category, names) in [(actor_category, actors), (tag_category, tags)] {
            for name in names {
                let tag = db.get_or_create_tag(name, Some(category.into())).unwrap();
                db.add_file_tag(id, tag, 1.0).unwrap();
            }
        }
        id
    }

    fn rated(db: &Database, name: &str, actor: &str, rating: i64) -> i64 {
        let id = add(db, name, "", &[actor], &[]);
        db.set_file_rating(id, Some(rating)).unwrap();
        id
    }

    fn liked(profile: &TasteProfile, kind: TasteKind) -> Vec<&str> {
        profile
            .names
            .iter()
            .filter(|n| n.kind == kind)
            .map(|n| n.name.as_str())
            .collect()
    }

    fn picked(profile: &TasteProfile) -> Vec<i64> {
        profile.picks.iter().map(|p| p.file.file.id).collect()
    }

    #[test]
    fn too_few_records_give_no_result() {
        let db = open();
        for i in 0..4 {
            rated(&db, &format!("a{i}"), "Ada", 5);
        }
        add(&db, "new", "", &["Ada"], &[]);
        let profile = db.taste_profile().unwrap();
        assert_eq!((profile.samples, profile.required), (4, 5));
        assert!(profile.names.is_empty() && profile.picks.is_empty());
    }

    #[test]
    fn many_good_files_beat_one_perfect_file_and_dislikes_are_left_out() {
        let db = open();
        for i in 0..6 {
            rated(&db, &format!("a{i}"), "Ada", 4 + i % 2);
        }
        rated(&db, "b", "Bea", 5);
        rated(&db, "c", "Cid", 1);
        let profile = db.taste_profile().unwrap();
        assert_eq!(liked(&profile, TasteKind::Actor), ["Ada", "Bea"]);
        let ada = &profile.names[0];
        assert_eq!((ada.rated, ada.played), (6, 0));
        assert_eq!(ada.average_rating, Some(4.5));
        assert_eq!(db.query_library(&ada.query).unwrap().total, 6);
    }

    #[test]
    fn replays_are_capped() {
        let db = open();
        let replayed = add(&db, "r", "", &["Replay"], &[]);
        for _ in 0..50 {
            db.record_file_play(replayed).unwrap();
        }
        for i in 0..4 {
            rated(&db, &format!("a{i}"), "Ada", 4);
        }
        let profile = db.taste_profile().unwrap();
        assert_eq!(liked(&profile, TasteKind::Actor), ["Ada", "Replay"]);
    }

    #[test]
    fn picks_are_unwatched_present_files_with_reasons() {
        let db = open();
        for i in 0..5 {
            let id = add(&db, &format!("a{i}"), "Studio X", &["Ada"], &["Outdoor"]);
            db.set_file_rating(id, Some(5)).unwrap();
        }
        rated(&db, "bad", "Cid", 1);
        let best = add(&db, "best", "STUDIO X", &["Ada"], &["Outdoor"]);
        let some = add(&db, "some", "", &["New"], &["Outdoor"]);
        add(&db, "disliked", "", &["Cid"], &[]);
        add(&db, "unknown", "", &["New"], &[]);
        let gone = add(&db, "gone", "", &["Ada"], &[]);
        db.update_file_status(gone, file_status::missing).unwrap();
        let copy = add(&db, "copy", "", &["Ada"], &[]);
        db.update_file_status(copy, file_status::suspected_duplicate)
            .unwrap();

        let profile = db.taste_profile().unwrap();
        assert_eq!(picked(&profile), [best, some]);
        assert_eq!(profile.picks[0].reasons.len(), 3);
        assert_eq!(profile.picks[1].reasons[0].name, "Outdoor");
        // Both spellings are one studio, and its link lists all of them
        let studios: Vec<_> = profile
            .names
            .iter()
            .filter(|n| n.kind == TasteKind::Studio)
            .collect();
        assert_eq!(studios.len(), 1);
        assert_eq!(db.query_library(&studios[0].query).unwrap().total, 6);
    }

    #[test]
    fn one_actor_fills_at_most_three_picks() {
        let db = open();
        for i in 0..5 {
            rated(&db, &format!("a{i}"), "Ada", 5);
            add(&db, &format!("n{i}"), "", &["Ada"], &[]);
        }
        assert_eq!(db.taste_profile().unwrap().picks.len(), 3);
    }

    #[test]
    fn actor_without_records_is_capped_too() {
        let db = open();
        for i in 0..5 {
            let id = add(&db, &format!("a{i}"), "", &["Ada"], &["Outdoor"]);
            db.set_file_rating(id, Some(5)).unwrap();
            add(&db, &format!("n{i}"), "", &["New"], &["Outdoor"]);
        }
        assert_eq!(db.taste_profile().unwrap().picks.len(), 3);
    }

    #[test]
    fn merged_names_count_together() {
        let db = open();
        for i in 0..3 {
            rated(&db, &format!("a{i}"), "Ada", 5);
            rated(&db, &format!("b{i}"), "Ada Old", 5);
        }
        db.merge_names(NameKind::Actor, &["Ada Old".into(), "Ada".into()], "Ada")
            .unwrap();
        let profile = db.taste_profile().unwrap();
        assert_eq!(liked(&profile, TasteKind::Actor), ["Ada"]);
        assert_eq!(profile.names[0].rated, 6);
    }
}
