//! Follow actors / studios, list their new releases and keep a wanted list (#78)
//!
//! Only reads public catalogue data through the user's own StashDB-compatible
//! or ThePornDB API key, and the public RSS / Atom feeds the user adds (#85). Nothing here
//! downloads a video or touches files on disk.

use crate::database::{scrape_source_public_url, Database};
use crate::feeds;
use crate::name_aliases::NameKind;
use crate::number_rules::{NumberFinder, NumberRule};
use crate::scraper::{
    normalize_stashdb_graphql_url, stashdb_graphql, JsonPostProbe, SourceFailure,
};
use crate::settings::AppSettings;
use crate::theporndb::{self, JsonGetProbe};
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SOURCE_STASHDB: &str = "stashdb";
/// Its follows use this as endpoint
const SOURCE_THEPORNDB: &str = "theporndb";
#[allow(non_upper_case_globals)]
const catalogues: [&str; 2] = [SOURCE_STASHDB, SOURCE_THEPORNDB];
const SOURCE_MANUAL: &str = "manual";
/// A feed is a studio follow with this endpoint and its address as remote id;
/// its releases use this source and their own address as remote id
const SOURCE_FEED: &str = "feed";
#[allow(non_upper_case_globals)]
const page_size: usize = 50;
/// The most ThePornDB answers at once
#[allow(non_upper_case_globals)]
const theporndb_page_size: usize = 25;
#[allow(non_upper_case_globals)]
const max_pages: usize = 4;
#[allow(non_upper_case_globals)]
const error_log_category: &str = "follow";

/// A person or studio found on the source, shown when the name is ambiguous
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FollowCandidate {
    /// `stashdb` or `theporndb`
    pub source: String,
    pub remote_id: String,
    pub name: String,
    /// Disambiguation, aliases or parent studio
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowSearch {
    pub found: Vec<FollowCandidate>,
    /// Why a source could not be searched, while another one answered
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Follow {
    pub id: i64,
    pub kind: NameKind,
    /// `stashdb`, `theporndb` or `feed`
    pub source: String,
    /// An RSS or Atom address, not a person or studio
    #[serde(skip)]
    pub feed: bool,
    /// Name in this library
    pub name: String,
    pub remote_id: String,
    /// Name on the source
    pub remote_name: String,
    pub last_checked_at: Option<String>,
    pub last_error: Option<String>,
    #[serde(skip)]
    endpoint: String,
    #[serde(skip)]
    baseline_done: bool,
    /// Saved by a version that recorded only the first page (1; now 2)
    #[serde(skip)]
    shallow_baseline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReleaseStatus {
    New,
    Wanted,
    Ignored,
}

impl ReleaseStatus {
    fn as_str(self) -> &'static str {
        match self {
            ReleaseStatus::New => "new",
            ReleaseStatus::Wanted => "wanted",
            ReleaseStatus::Ignored => "ignored",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub id: i64,
    pub number: Option<String>,
    pub title: Option<String>,
    pub studio: Option<String>,
    pub release_date: Option<String>,
    /// Followed names this release came from
    pub followed: Vec<String>,
    pub links: Vec<ReleaseLink>,
    /// Library file that already is this release
    pub owned_file_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseLink {
    /// `StashDB`, `ThePornDB` or the site's host name
    pub name: String,
    pub url: String,
}

/// `endpoint` is the GraphQL address of the follow that found it, when it still exists
fn release_link(source: &str, remote_id: &str, endpoint: Option<&str>) -> Option<ReleaseLink> {
    if source == SOURCE_FEED {
        let url = reqwest::Url::parse(remote_id).ok()?;
        return Some(ReleaseLink {
            name: url.host_str()?.trim_start_matches("www.").to_string(),
            url: remote_id.to_string(),
        });
    }
    let url = scrape_source_public_url(source, remote_id)?;
    if source == SOURCE_THEPORNDB {
        return Some(ReleaseLink { name: "ThePornDB".into(), url });
    }
    // A stash-box other than the public one
    let own = endpoint
        .and_then(|endpoint| reqwest::Url::parse(endpoint).ok())
        .filter(|endpoint| endpoint.host_str() != Some("stashdb.org"));
    if let Some(endpoint) = own {
        return Some(ReleaseLink {
            name: endpoint.host_str()?.to_string(),
            url: endpoint.join(&format!("scenes/{remote_id}")).ok()?.to_string(),
        });
    }
    Some(ReleaseLink {
        name: "StashDB".into(),
        url,
    })
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FollowCheck {
    pub checked: usize,
    pub failed: usize,
    pub added: usize,
}

#[derive(Debug, Clone)]
struct RemoteScene {
    remote_id: String,
    code: Option<String>,
    title: Option<String>,
    studio: Option<String>,
    release_date: Option<String>,
    /// Listed before this follow read that far, so not news
    backlog: bool,
}

fn db_error(err: rusqlite::Error) -> String {
    format!("追蹤資料處理失敗: {err}")
}

/// `ssni-644` and `SSNI644` are the same number
pub(crate) fn number_key(number: &str) -> String {
    number
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

impl Database {
    pub(crate) fn install_follows_schema(&self) -> SqliteResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS Follows (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK (kind IN ('actor', 'studio')),
                name TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                remote_id TEXT NOT NULL,
                remote_name TEXT NOT NULL,
                baseline_done INTEGER NOT NULL DEFAULT 0,
                last_checked_at DATETIME,
                last_error TEXT,
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE (endpoint, kind, remote_id)
            );
            CREATE TABLE IF NOT EXISTS Releases (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source TEXT NOT NULL,
                remote_id TEXT NOT NULL,
                code TEXT,
                title TEXT,
                studio TEXT,
                release_date TEXT,
                status TEXT NOT NULL
                    CHECK (status IN ('baseline', 'new', 'wanted', 'ignored')),
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE (source, remote_id)
            );
            CREATE INDEX IF NOT EXISTS idx_releases_status ON Releases(status);
            CREATE TABLE IF NOT EXISTS ReleaseFollows (
                release_id INTEGER NOT NULL REFERENCES Releases(id) ON DELETE CASCADE,
                follow_id INTEGER NOT NULL REFERENCES Follows(id) ON DELETE CASCADE,
                PRIMARY KEY (release_id, follow_id)
            );",
        )
    }

    pub fn list_follows(&self) -> SqliteResult<Vec<Follow>> {
        let mut follows = self
            .conn
            .prepare(
                "SELECT id, kind, name, remote_id, remote_name, last_checked_at, last_error,
                        endpoint, baseline_done
                 FROM Follows ORDER BY name COLLATE NOCASE, id",
            )?
            .query_map([], |row| {
                let endpoint: String = row.get(7)?;
                Ok(Follow {
                    id: row.get(0)?,
                    source: match endpoint.as_str() {
                        SOURCE_FEED | SOURCE_THEPORNDB => endpoint.clone(),
                        _ => SOURCE_STASHDB.into(),
                    },
                    feed: endpoint == SOURCE_FEED,
                    kind: match row.get::<_, String>(1)?.as_str() {
                        "studio" => NameKind::Studio,
                        _ => NameKind::Actor,
                    },
                    name: row.get(2)?,
                    remote_id: row.get(3)?,
                    remote_name: row.get(4)?,
                    last_checked_at: row.get(5)?,
                    last_error: row.get(6)?,
                    endpoint,
                    baseline_done: row.get(8)?,
                    shallow_baseline: row.get::<_, i64>(8)? == 1,
                })
            })?
            .collect::<SqliteResult<Vec<_>>>()?;
        // A later alias merge renames the person in the library
        for follow in follows.iter_mut().filter(|f| !f.feed) {
            follow.name = self.canonical_name(follow.kind, &follow.name)?;
        }
        Ok(follows)
    }

    fn add_follow(
        &self,
        kind: NameKind,
        name: &str,
        endpoint: &str,
        candidate: &FollowCandidate,
    ) -> SqliteResult<i64> {
        self.conn.query_row(
            "INSERT INTO Follows (kind, name, endpoint, remote_id, remote_name)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (endpoint, kind, remote_id) DO UPDATE SET name = excluded.name
             RETURNING id",
            params![
                kind.as_str(),
                name.trim(),
                endpoint,
                candidate.remote_id,
                candidate.name
            ],
            |row| row.get(0),
        )
    }

    /// Stop following. Wanted releases stay; the rest go with their last follow
    pub fn remove_follow(&self, id: i64) -> SqliteResult<bool> {
        let tx = self.conn.unchecked_transaction()?;
        self.conn
            .execute("DELETE FROM ReleaseFollows WHERE follow_id = ?1", [id])?;
        let removed = self.conn.execute("DELETE FROM Follows WHERE id = ?1", [id])?;
        self.conn.execute(
            "DELETE FROM Releases WHERE status <> 'wanted'
             AND id NOT IN (SELECT release_id FROM ReleaseFollows)",
            [],
        )?;
        tx.commit()?;
        Ok(removed > 0)
    }

    /// Save what a check read; returns how many releases are news. When it is not
    /// `complete`, what it did not reach still counts as unread
    fn store_check(
        &self,
        follow: &Follow,
        scenes: &[RemoteScene],
        finder: &NumberFinder,
        complete: bool,
    ) -> SqliteResult<usize> {
        let (follow_id, baseline) = (follow.id, !follow.baseline_done);
        let source = &follow.source;
        let tx = self.immediate_tx()?;
        // Old works that were only catalogued later are not news
        let floor: Option<String> = self
            .conn
            .query_row(
                "SELECT date(created_at, '-60 days') FROM Follows WHERE id = ?1",
                [follow_id],
                |row| row.get(0),
            )
            .optional()?;
        // Unfollowed while the source was answering
        let Some(floor) = floor else { return Ok(0) };
        // The same work from another source keeps what the user decided about it.
        // What a feed listed when it was added was never shown, so it decides nothing.
        let mut decided: HashMap<String, String> = HashMap::new();
        for row in self.numbered_releases(finder)? {
            if row.source != SOURCE_FEED || row.status != "baseline" {
                decided.insert(row.key, row.status);
            }
        }
        let mut added = 0;
        for scene in scenes {
            let recent = scene.release_date.as_deref().is_none_or(|date| {
                // Partial dates such as `2026` compare on their own length
                floor.get(..date.len()).is_none_or(|floor| date >= floor)
            });
            let key = scene.code.as_deref().and_then(|code| finder.find(code));
            let key = key.map(|m| number_key(&m.number));
            let known = key.as_ref().and_then(|key| decided.get(key)).cloned();
            let news = known.is_none() && !baseline && recent && !scene.backlog;
            let status = match &known {
                Some(status) => status.as_str(),
                None if news => "new",
                None => "baseline",
            };
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO Releases
                    (source, remote_id, code, title, studio, release_date, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    source,
                    scene.remote_id,
                    scene.code,
                    scene.title,
                    scene.studio,
                    scene.release_date,
                    status
                ],
            )?;
            if inserted == 0 {
                self.conn.execute(
                    "UPDATE Releases SET code = ?3, title = ?4, studio = ?5, release_date = ?6
                     WHERE source = ?1 AND remote_id = ?2",
                    params![
                        source,
                        scene.remote_id,
                        scene.code,
                        scene.title,
                        scene.studio,
                        scene.release_date
                    ],
                )?;
            } else if news {
                added += 1;
                // The next one with this number is the same news
                if let Some(key) = key {
                    decided.insert(key, status.to_string());
                }
            }
            self.conn.execute(
                "INSERT OR IGNORE INTO ReleaseFollows (release_id, follow_id)
                 SELECT id, ?3 FROM Releases WHERE source = ?1 AND remote_id = ?2",
                params![source, scene.remote_id, follow_id],
            )?;
        }
        self.conn.execute(
            "UPDATE Follows SET baseline_done = iif(?2, 2, baseline_done),
                last_checked_at = CURRENT_TIMESTAMP, last_error = NULL WHERE id = ?1",
            params![follow_id, complete],
        )?;
        tx.commit()?;
        Ok(added)
    }

    /// Every release with a real number. Studios may use any code, so only those
    /// and typed-in ones are the same work when they match.
    fn numbered_releases(&self, finder: &NumberFinder) -> SqliteResult<Vec<NumberedRelease>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, source, code, status FROM Releases WHERE code IS NOT NULL")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (id, source, code, status): (i64, String, String, String) = row?;
            let number = match finder.find(&code) {
                Some(m) => m.number,
                None if source == SOURCE_MANUAL => code,
                None => continue,
            };
            found.push(NumberedRelease {
                id,
                source,
                status,
                key: number_key(&number),
            });
        }
        Ok(found)
    }

    fn store_check_error(&self, follow_id: i64, message: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Follows SET last_checked_at = CURRENT_TIMESTAMP, last_error = ?2
             WHERE id = ?1",
            params![follow_id, message],
        )?;
        Ok(())
    }

    fn release_is_known(&self, source: &str, remote_id: &str) -> SqliteResult<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM Releases WHERE source = ?1 AND remote_id = ?2)",
            params![source, remote_id],
            |row| row.get(0),
        )
    }

    /// Files already in the library, by catalogue id and by number
    fn owned_index(&self, finder: &NumberFinder) -> SqliteResult<OwnedIndex> {
        let mut index = OwnedIndex::default();
        let mut stmt = self.conn.prepare(
            "SELECT s.remote_id, s.file_id FROM ScrapeSourceIds s
             JOIN Files f ON f.id = s.file_id
             WHERE s.source IN (?1, ?2) AND f.status <> ?3",
        )?;
        let missing = crate::file_status::missing;
        for row in stmt.query_map(params![SOURCE_STASHDB, SOURCE_THEPORNDB, missing], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })? {
            let (remote_id, file_id) = row?;
            index.remote.insert(remote_id, file_id);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM Files WHERE status <> ?1")?;
        for row in stmt.query_map([missing], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })? {
            let (file_id, path) = row?;
            let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
            let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
            if let Some(found) = finder.find(stem) {
                index.numbers.insert(number_key(&found.number), file_id);
            }
        }
        Ok(index)
    }

    pub fn list_releases(
        &self,
        status: ReleaseStatus,
        rules: &[NumberRule],
    ) -> SqliteResult<Vec<Release>> {
        let mut followed: HashMap<i64, Vec<&Follow>> = HashMap::new();
        let follows = self.list_follows()?;
        let follows: HashMap<i64, &Follow> = follows.iter().map(|f| (f.id, f)).collect();
        let mut stmt = self.conn.prepare(
            "SELECT rf.release_id, rf.follow_id FROM ReleaseFollows rf
             JOIN Releases r ON r.id = rf.release_id WHERE r.status = ?1",
        )?;
        for row in stmt.query_map([status.as_str()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })? {
            let (release_id, follow_id) = row?;
            if let Some(follow) = follows.get(&follow_id) {
                followed.entry(release_id).or_default().push(follow);
            }
        }

        // Feeds last: they tell when something was posted, not when it was released
        let mut stmt = self.conn.prepare(
            "SELECT id, source, remote_id, code, title, studio, release_date
             FROM Releases WHERE status = ?1
             ORDER BY source = 'feed', release_date DESC, id DESC",
        )?;
        let rows = stmt
            .query_map([status.as_str()], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })?
            .collect::<SqliteResult<Vec<_>>>()?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let finder = NumberFinder::new(rules);
        let owned = self.owned_index(&finder)?;
        let mut cards: Vec<Release> = Vec::new();
        let mut card_of: HashMap<String, usize> = HashMap::new();
        rows.into_iter()
            .map(|(id, source, remote_id, code, title, studio, release_date)| {
                let manual = source == SOURCE_MANUAL;
                // Studios may use any code, so only real numbers match by name
                let number = match &code {
                    Some(code) if manual => Some(code.clone()),
                    Some(code) => finder.find(code).map(|m| m.number),
                    None => None,
                };
                let owned_file_id = owned.remote.get(&remote_id).copied().or_else(|| {
                    owned.numbers.get(&number_key(number.as_deref()?)).copied()
                });
                let key = number.as_deref().map(number_key);
                let from = followed.remove(&id).unwrap_or_default();
                let endpoint = from.first().map(|f| f.endpoint.as_str());
                let release = Release {
                    id,
                    number: number.or(code),
                    title,
                    studio,
                    release_date,
                    followed: from.iter().map(|f| f.name.clone()).collect(),
                    links: release_link(&source, &remote_id, endpoint).into_iter().collect(),
                    owned_file_id,
                };
                (key, release)
            })
            // One card for each work, whatever the number of sources
            .for_each(|(key, release)| {
                let known = key.as_ref().and_then(|key| card_of.get(key));
                if let Some(card) = known.map(|&at| &mut cards[at]) {
                    card.title = card.title.take().or(release.title);
                    card.studio = card.studio.take().or(release.studio);
                    card.release_date = card.release_date.take().or(release.release_date);
                    card.owned_file_id = card.owned_file_id.or(release.owned_file_id);
                    for name in release.followed {
                        if !card.followed.contains(&name) {
                            card.followed.push(name);
                        }
                    }
                    card.links.extend(release.links);
                    return;
                }
                if let Some(key) = key {
                    card_of.insert(key, cards.len());
                }
                cards.push(release);
            });
        cards.sort_by(|a, b| (&b.release_date, b.id).cmp(&(&a.release_date, a.id)));
        Ok(cards)
    }

    /// New releases that are not in the library yet, for the sidebar
    pub fn count_new_releases(&self, rules: &[NumberRule]) -> SqliteResult<usize> {
        Ok(self
            .list_releases(ReleaseStatus::New, rules)?
            .iter()
            .filter(|r| r.owned_file_id.is_none())
            .count())
    }

    /// Marks these releases and the same works from other sources
    pub fn set_release_status(
        &self,
        ids: &[i64],
        status: ReleaseStatus,
        rules: &[NumberRule],
    ) -> SqliteResult<usize> {
        let tx = self.immediate_tx()?;
        let numbered = self.numbered_releases(&NumberFinder::new(rules))?;
        let mut ids: HashSet<i64> = ids.iter().copied().collect();
        let keys: HashSet<&str> = numbered
            .iter()
            .filter(|r| ids.contains(&r.id))
            .map(|r| r.key.as_str())
            .collect();
        ids.extend(numbered.iter().filter(|r| keys.contains(r.key.as_str())).map(|r| r.id));
        let mut changed = 0;
        for id in ids {
            // A typed-in number exists only while it is wanted
            changed += if status == ReleaseStatus::Wanted {
                0
            } else {
                self.conn.execute(
                    "DELETE FROM Releases WHERE id = ?1 AND source = ?2",
                    params![id, SOURCE_MANUAL],
                )?
            };
            changed += self.conn.execute(
                "UPDATE Releases SET status = ?2 WHERE id = ?1",
                params![id, status.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Add a typed-in number; reuses the followed release when it is known
    pub fn add_wanted_number(&self, text: &str, rules: &[NumberRule]) -> Result<String, String> {
        let text = text.trim();
        let finder = NumberFinder::new(rules);
        let number = finder
            .find(text)
            .map(|m| m.number)
            .unwrap_or_else(|| text.to_uppercase());
        let key = number_key(&number);
        if key.is_empty() {
            return Err("請輸入番號".into());
        }
        let known = self
            .conn
            .prepare("SELECT id, code FROM Releases WHERE code IS NOT NULL")
            .and_then(|mut stmt| {
                stmt.query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<SqliteResult<Vec<_>>>()
            })
            .map_err(db_error)?
            .into_iter()
            .find(|(_, code)| {
                number_key(code) == key
                    || finder.find(code).is_some_and(|m| number_key(&m.number) == key)
            });
        match known {
            Some((id, _)) => self
                .set_release_status(&[id], ReleaseStatus::Wanted, rules)
                .map(|_| ()),
            None => self
                .conn
                .execute(
                    "INSERT INTO Releases (source, remote_id, code, status)
                     VALUES (?1, ?2, ?3, 'wanted')",
                    params![SOURCE_MANUAL, key, number],
                )
                .map(|_| ()),
        }
        .map_err(db_error)?;
        Ok(number)
    }

    fn has_due_follow(&self) -> SqliteResult<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM Follows WHERE last_checked_at IS NULL
                 OR last_checked_at <= datetime('now', '-24 hours') LIMIT 1",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}

struct NumberedRelease {
    id: i64,
    source: String,
    status: String,
    key: String,
}

#[derive(Default)]
struct OwnedIndex {
    remote: HashMap<String, i64>,
    numbers: HashMap<String, i64>,
}

#[allow(non_upper_case_globals)]
const search_actor_query: &str = "query($term: String!) { found: searchPerformer(term: $term, limit: 10) { id name disambiguation aliases } }";
#[allow(non_upper_case_globals)]
const search_studio_query: &str =
    "query($term: String!) { found: searchStudio(term: $term, limit: 10) { id name parent { name } } }";
#[allow(non_upper_case_globals)]
const scenes_query: &str = "query($input: SceneQueryInput!) { queryScenes(input: $input) { scenes { id title code date studio { name } } } }";

fn text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn source_label(source: &str) -> &'static str {
    if source == SOURCE_THEPORNDB { "ThePornDB" } else { "StashDB" }
}

fn ensure_source_ready(source: &str, settings: &AppSettings) -> Result<(), String> {
    let (enabled, secret, secret_name) = match source {
        SOURCE_THEPORNDB => (
            settings.theporndb_source.enabled,
            &settings.theporndb_api_token,
            "token",
        ),
        _ => (settings.stashdb_source.enabled, &settings.stashdb_api_key, "API key"),
    };
    let label = source_label(source);
    if !enabled {
        return Err(format!("{label} 來源已停用，請到設定的「刮削來源」開啟"));
    }
    if secret.trim().is_empty() {
        return Err(format!("尚未設定 {label} {secret_name}，請到設定的「刮削來源」填寫"));
    }
    Ok(())
}

/// Look the name up in every catalogue the user has set up
pub async fn search_candidates(
    kind: NameKind,
    name: &str,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    get: &JsonGetProbe,
) -> Result<FollowSearch, String> {
    let mut result = FollowSearch::default();
    let ready: Vec<&str> = catalogues
        .into_iter()
        .filter(|source| ensure_source_ready(source, settings).is_ok())
        .collect();
    if ready.is_empty() {
        return Err(
            "沒有可用的來源，請到設定的「刮削來源」開啟 StashDB 並填寫 API key，或開啟 ThePornDB 並填寫 token"
                .into(),
        );
    }
    for source in &ready {
        let found = match *source {
            SOURCE_THEPORNDB => search_theporndb(kind, name.trim(), settings, get).await,
            _ => search_stashdb(kind, name.trim(), settings, probe).await,
        };
        match found {
            Ok(found) => result.found.extend(found),
            Err(e) => result.problems.push(user_message(source, &e)),
        }
    }
    if result.problems.len() == ready.len() {
        return Err(result.problems.join("；"));
    }
    Ok(result)
}

fn candidate(
    source: &str,
    item: &Value,
    remote_id: Option<String>,
    parent: Option<String>,
) -> Option<FollowCandidate> {
    let mut notes: Vec<String> = Vec::new();
    notes.extend(text(item, "/disambiguation"));
    notes.extend(parent.map(|p| format!("隸屬 {p}")));
    let aliases: Vec<&str> = item["aliases"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).take(5).collect())
        .unwrap_or_default();
    if !aliases.is_empty() {
        notes.push(format!("別名 {}", aliases.join("、")));
    }
    Some(FollowCandidate {
        source: source.into(),
        remote_id: remote_id?,
        name: text(item, "/name")?,
        note: notes.join("；"),
    })
}

async fn search_stashdb(
    kind: NameKind,
    name: &str,
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> Result<Vec<FollowCandidate>, SourceFailure> {
    let query = match kind {
        NameKind::Actor => search_actor_query,
        NameKind::Studio => search_studio_query,
    };
    let data = stashdb_graphql(settings, probe, query, json!({ "term": name })).await?;
    let found = data["found"].as_array().ok_or_else(|| {
        SourceFailure::new(SOURCE_STASHDB, "StashDB 回傳的格式無法辨識", false)
    })?;
    Ok(found
        .iter()
        .filter_map(|item| {
            candidate(SOURCE_STASHDB, item, text(item, "/id"), text(item, "/parent/name"))
        })
        .collect())
}

async fn search_theporndb(
    kind: NameKind,
    name: &str,
    settings: &AppSettings,
    get: &JsonGetProbe,
) -> Result<Vec<FollowCandidate>, SourceFailure> {
    // Its release lists filter by the numeric id, which has another name on each
    let (path, id) = match kind {
        NameKind::Actor => ("performers", "_id"),
        NameKind::Studio => ("sites", "id"),
    };
    let params = [("q", name), ("orderBy", "MOST_RELEVANT"), ("per_page", "10")];
    let found = theporndb::list(settings, get, path, &params).await?;
    Ok(found
        .iter()
        .filter_map(|item| {
            let parent = text(item, "/parent/name").or_else(|| text(item, "/network/name"));
            let parent = parent.filter(|p| Some(p.as_str()) != item["name"].as_str());
            candidate(SOURCE_THEPORNDB, item, item[id].as_u64().map(|id| id.to_string()), parent)
        })
        .collect())
}

fn user_message(source: &str, err: &SourceFailure) -> String {
    let label = source_label(source);
    match err.http_status {
        Some(401 | 403) if source == SOURCE_THEPORNDB => {
            format!("{label} 拒絕存取，請確認 token")
        }
        Some(401 | 403) => format!("{label} 拒絕存取，請確認 API key"),
        Some(429) => format!("{label} 要求放慢查詢，請稍後再試"),
        _ => err.message.clone(),
    }
}

/// One page of `/jav` or `/scenes`, newest first
async fn fetch_theporndb(
    follow: &Follow,
    list: &str,
    page: usize,
    settings: &AppSettings,
    get: &JsonGetProbe,
    finder: &NumberFinder,
) -> Result<Vec<RemoteScene>, SourceFailure> {
    let (page, per_page) = (page.to_string(), theporndb_page_size.to_string());
    let mut params = vec![
        ("orderBy", "recently_released"),
        ("page", page.as_str()),
        ("per_page", per_page.as_str()),
    ];
    match follow.kind {
        NameKind::Actor => params.push(("performer_id", &follow.remote_id)),
        // Includes the sites below it
        NameKind::Studio => params.extend([
            ("site_id", follow.remote_id.as_str()),
            ("site_operation", "Site/Parent/Network"),
        ]),
    }
    let scenes = theporndb::list(settings, get, list, &params).await?;
    // A filter the service ignored would list everybody's releases as news
    if !scenes.is_empty() && !scenes.iter().any(|scene| belongs_to(scene, follow)) {
        let message = format!("ThePornDB 回傳的不是「{}」的作品，未列入", follow.remote_name);
        return Err(SourceFailure::new(SOURCE_THEPORNDB, message, false));
    }
    Ok(scenes
        .iter()
        .filter_map(|scene| {
            let title = text(scene, "/title");
            let in_title = || Some(finder.find(title.as_deref()?)?.number);
            Some(RemoteScene {
                remote_id: format!("{list}/{}", text(scene, "/id")?),
                code: text(scene, "/sku")
                    .or_else(|| (list == "jav").then(in_title).flatten()),
                studio: text(scene, "/site/name"),
                release_date: text(scene, "/date"),
                backlog: false,
                title,
            })
        })
        .collect())
}

fn belongs_to(scene: &Value, follow: &Follow) -> bool {
    let same = |item: &Value| {
        let id = |key: &str| item[key].as_u64().is_some_and(|id| id.to_string() == follow.remote_id);
        id("_id") || id("id") || item["name"].as_str() == Some(follow.remote_name.as_str())
    };
    match follow.kind {
        NameKind::Actor => scene["performers"]
            .as_array()
            .is_some_and(|all| all.iter().any(|p| same(p) || same(&p["parent"]))),
        NameKind::Studio => {
            let site = &scene["site"];
            let above = |key: &str| site[key].as_u64().map(|id| id.to_string());
            same(site)
                || same(&site["parent"])
                || same(&site["network"])
                || above("parent_id").as_ref() == Some(&follow.remote_id)
                || above("network_id").as_ref() == Some(&follow.remote_id)
        }
    }
}

async fn fetch_stashdb(
    follow: &Follow,
    page: usize,
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> Result<Vec<RemoteScene>, SourceFailure> {
    let mut input = json!({
        "page": page, "per_page": page_size, "sort": "DATE", "direction": "DESC",
    });
    match follow.kind {
        NameKind::Actor => {
            input["performers"] = json!({ "value": [follow.remote_id], "modifier": "INCLUDES" });
        }
        // Includes the studio's own sub-studios
        NameKind::Studio => input["parentStudio"] = json!(follow.remote_id),
    }
    let data = stashdb_graphql(settings, probe, scenes_query, json!({ "input": input })).await?;
    let scenes = data
        .pointer("/queryScenes/scenes")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            SourceFailure::new(SOURCE_STASHDB, "StashDB 回傳的格式無法辨識", false)
        })?;
    Ok(scenes
        .iter()
        .filter_map(|scene| {
            Some(RemoteScene {
                remote_id: text(scene, "/id")?,
                code: text(scene, "/code"),
                title: text(scene, "/title"),
                studio: text(scene, "/studio/name"),
                release_date: text(scene, "/date"),
                backlog: false,
            })
        })
        .collect())
}

fn lock(db: &Arc<Mutex<Database>>) -> Result<std::sync::MutexGuard<'_, Database>, String> {
    db.lock().map_err(|e| format!("Database lock error: {e}"))
}

/// Whether a page still reaches works that can be news. The lists are newest first;
/// partial dates such as `2026` compare on their own length
fn is_recent(page: &[RemoteScene], cutoff: &str) -> bool {
    let last = page.iter().rev().find_map(|scene| scene.release_date.as_deref());
    last.is_none_or(|date| cutoff.get(..date.len()).is_none_or(|cutoff| date >= cutoff))
}

/// Check one follow without holding the DB lock during requests. News from the pages
/// before a failed one counts
async fn check_one(
    db: &Arc<Mutex<Database>>,
    follow: &Follow,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    get: &JsonGetProbe,
) -> Result<(usize, Option<SourceFailure>), String> {
    let finder = NumberFinder::new(&settings.number_rules);
    let theporndb = follow.source == SOURCE_THEPORNDB;
    let (lists, full_page): (&[&str], usize) = if theporndb {
        (&["jav", "scenes"], theporndb_page_size)
    } else {
        (&["scenes"], page_size)
    };
    let mut scenes = Vec::new();
    let cutoff: String = lock(db)?
        .conn
        .query_row("SELECT date('now', '-60 days')", [], |row| row.get(0))
        .map_err(db_error)?;
    let mut failure = None;
    'lists: for list in lists {
        // Earlier versions read on only while everything was new, and just one page first
        let mut read_before = true;
        let list_start = scenes.len();
        for page in 1..=max_pages {
            let batch = if theporndb {
                fetch_theporndb(follow, list, page, settings, get, &finder).await
            } else {
                fetch_stashdb(follow, page, settings, probe).await
            };
            let mut batch = match batch {
                Ok(batch) => batch,
                Err(e) => {
                    // Once stored these count as known, and the next check would not
                    // read on to the news below them
                    if read_before {
                        scenes.truncate(list_start);
                    }
                    failure = Some(e);
                    break 'lists;
                }
            };
            let full = batch.len() == full_page;
            let mut all_unknown = true;
            {
                let guard = lock(db)?;
                for scene in &batch {
                    if guard
                        .release_is_known(&follow.source, &scene.remote_id)
                        .map_err(db_error)?
                    {
                        all_unknown = false;
                        break;
                    }
                }
            }
            if follow.shallow_baseline && !read_before {
                batch.iter_mut().for_each(|scene| scene.backlog = true);
            }
            read_before &= follow.baseline_done && all_unknown;
            // A work added late can be below newer ones that are already known
            let more = full && (read_before || is_recent(&batch, &cutoff));
            scenes.extend(batch);
            if !more {
                break;
            }
        }
    }
    if failure.is_some() && (!follow.baseline_done || scenes.is_empty()) {
        return Ok((0, failure));
    }
    let added = lock(db)?
        .store_check(follow, &scenes, &finder, failure.is_none())
        .map_err(db_error)?;
    Ok((added, failure))
}

/// The number of a feed's release is in its title
fn feed_scenes(feed: feeds::Feed, finder: &NumberFinder) -> Vec<RemoteScene> {
    feed.items
        .into_iter()
        .map(|item| RemoteScene {
            remote_id: item.link,
            code: item
                .title
                .as_deref()
                .and_then(|title| Some(finder.find(title)?.number)),
            title: item.title,
            studio: None,
            release_date: item.date,
            backlog: false,
        })
        .collect()
}

#[allow(non_upper_case_globals)]
static check_running: AtomicBool = AtomicBool::new(false);

struct CheckGuard;

impl CheckGuard {
    fn acquire() -> Result<Self, String> {
        while check_running.swap(true, Ordering::AcqRel) {
            // Tests run side by side in one process, so there they take turns
            if !cfg!(test) {
                return Err("正在檢查新作，請稍候".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(Self)
    }
}

impl Drop for CheckGuard {
    fn drop(&mut self) {
        check_running.store(false, Ordering::Release);
    }
}

pub async fn check_follows(
    db: &Arc<Mutex<Database>>,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    get: &JsonGetProbe,
) -> Result<FollowCheck, String> {
    let _running = CheckGuard::acquire()?;
    let follows = lock(db)?.list_follows().map_err(db_error)?;
    let ready = |f: &Follow| if f.feed { Ok(()) } else { ensure_source_ready(&f.source, settings) };
    if let Some(Err(reason)) = follows.first().map(ready) {
        if follows.iter().all(|f| ready(f).is_err()) {
            return Err(reason);
        }
    }
    let (feeds, follows): (Vec<_>, Vec<_>) = follows.into_iter().partition(|f| f.feed);
    let mut result = check_list(db, follows, settings, probe, get).await?;
    let finder = NumberFinder::new(&settings.number_rules);
    for follow in feeds {
        match feeds::read(&follow.remote_id, get).await {
            Ok(feed) => {
                let scenes = feed_scenes(feed, &finder);
                let stored = lock(db)?.store_check(&follow, &scenes, &finder, true);
                result.checked += 1;
                result.added += stored.map_err(db_error)?;
            }
            Err(message) => {
                result.failed += 1;
                record_failure(db, &follow, &message)?;
            }
        }
    }
    Ok(result)
}

/// Follow an RSS or Atom address; what it lists now is recorded, not shown as new
pub async fn follow_feed(
    db: &Arc<Mutex<Database>>,
    url: &str,
    settings: &AppSettings,
    get: &JsonGetProbe,
) -> Result<Follow, String> {
    let url = feeds::feed_url(url)?.to_string();
    let _running = CheckGuard::acquire()?;
    let known = |guard: &Database| -> Result<Option<Follow>, String> {
        let follows = guard.list_follows().map_err(db_error)?;
        Ok(follows.into_iter().find(|f| f.feed && f.remote_id == url))
    };
    if let Some(known) = known(&*lock(db)?)? {
        return Err(format!("已經加入過「{}」", known.name));
    }
    let feed = feeds::read(&url, get).await?;
    let candidate = FollowCandidate {
        source: SOURCE_FEED.into(),
        remote_id: url.clone(),
        name: feed.title.clone(),
        note: String::new(),
    };
    let finder = NumberFinder::new(&settings.number_rules);
    let guard = lock(db)?;
    guard
        .add_follow(NameKind::Studio, &feed.title, SOURCE_FEED, &candidate)
        .map_err(db_error)?;
    let follow = known(&guard)?.ok_or("找不到剛加入的來源")?;
    guard
        .store_check(&follow, &feed_scenes(feed, &finder), &finder, true)
        .map_err(db_error)?;
    Ok(known(&guard)?.unwrap_or(follow))
}

fn record_failure(
    db: &Arc<Mutex<Database>>,
    follow: &Follow,
    message: &str,
) -> Result<(), String> {
    let guard = lock(db)?;
    guard
        .store_check_error(follow.id, message)
        .map_err(db_error)?;
    // Repeating the same failure every day would bury other errors
    if follow.last_error.as_deref() != Some(message) {
        let line = format!("檢查「{}」的新作失敗：{message}", follow.name);
        guard
            .insert_error_log(error_log_category, None, None, &line, None)
            .map_err(db_error)?;
    }
    Ok(())
}

async fn check_list(
    db: &Arc<Mutex<Database>>,
    follows: Vec<Follow>,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    get: &JsonGetProbe,
) -> Result<FollowCheck, String> {
    let endpoint = normalize_stashdb_graphql_url(&settings.stashdb_url);
    let mut result = FollowCheck::default();
    // Set once a source itself refuses us, so the rest of its follows are not tried
    let mut stopped: HashMap<String, String> = catalogues
        .into_iter()
        .filter_map(|s| Some((s.to_string(), ensure_source_ready(s, settings).err()?)))
        .collect();
    for follow in follows {
        let moved = follow.source == SOURCE_STASHDB
            && normalize_stashdb_graphql_url(&follow.endpoint) != endpoint;
        let outcome = if moved {
            Err("StashDB 網址已變更，請取消後重新追蹤".to_string())
        } else if let Some(message) = stopped.get(&follow.source) {
            Err(message.clone())
        } else {
            let (added, failure) = check_one(db, &follow, settings, probe, get).await?;
            result.added += added;
            failure.map_or(Ok(()), |e| {
                let message = user_message(&follow.source, &e);
                if matches!(e.http_status, Some(401 | 403 | 429)) {
                    stopped.insert(follow.source.clone(), message.clone());
                }
                Err(message)
            })
        };
        match outcome {
            Ok(()) => result.checked += 1,
            Err(message) => {
                result.failed += 1;
                record_failure(db, &follow, &message)?;
            }
        }
    }
    Ok(result)
}

/// Follow a chosen candidate and record its existing works right away
pub async fn follow_candidate(
    db: &Arc<Mutex<Database>>,
    kind: NameKind,
    name: &str,
    candidate: &FollowCandidate,
    settings: &AppSettings,
    probe: &JsonPostProbe,
    get: &JsonGetProbe,
) -> Result<Follow, String> {
    if !catalogues.contains(&candidate.source.as_str()) {
        return Err("不支援的來源".into());
    }
    ensure_source_ready(&candidate.source, settings)?;
    if name.trim().is_empty() || candidate.remote_id.trim().is_empty() {
        return Err("缺少追蹤對象".into());
    }
    let find = |id: i64| -> Result<Follow, String> {
        lock(db)?
            .list_follows()
            .map_err(db_error)?
            .into_iter()
            .find(|f| f.id == id)
            .ok_or_else(|| "找不到追蹤對象".to_string())
    };
    let _running = CheckGuard::acquire()?;
    let endpoint = match candidate.source.as_str() {
        SOURCE_THEPORNDB => SOURCE_THEPORNDB.to_string(),
        _ => normalize_stashdb_graphql_url(&settings.stashdb_url),
    };
    let id = lock(db)?
        .add_follow(kind, name, &endpoint, candidate)
        .map_err(db_error)?;
    check_list(db, vec![find(id)?], settings, probe, get).await?;
    find(id)
}

/// Hourly poll; checks at most once a day and only when the user turned it on
pub fn spawn_follow_scheduler(db: Arc<Mutex<Database>>, app_data_dir: std::path::PathBuf) {
    std::thread::Builder::new()
        .name("idam-follow".into())
        .spawn(move || {
            let store = crate::settings::SettingsStore::new(&app_data_dir);
            std::thread::sleep(Duration::from_secs(60));
            loop {
                if let Err(e) = run_daily_check(&db, &store) {
                    crate::app_log::warn(&format!("daily follow check failed: {e}"));
                }
                std::thread::sleep(Duration::from_secs(60 * 60));
            }
        })
        .expect("spawn follow scheduler");
}

fn run_daily_check(
    db: &Arc<Mutex<Database>>,
    store: &crate::settings::SettingsStore,
) -> Result<(), String> {
    let settings = store.load().map_err(|e| e.to_string())?;
    if !settings.follow_check_daily || !lock(db)?.has_due_follow().map_err(db_error)? {
        return Ok(());
    }
    let probe = crate::scraper::reqwest_json_post_probe(Duration::from_secs(30))?;
    let get = crate::theporndb::reqwest_json_get_probe(Duration::from_secs(30))?;
    tauri::async_runtime::block_on(check_follows(db, &settings, &probe, &get)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn scene(id: &str, code: &str, date: &str) -> Value {
        json!({ "id": id, "title": format!("T {id}"), "code": code, "date": date,
                "studio": { "name": "Studio" } })
    }

    fn page(scenes: &[Value]) -> (u16, String) {
        (200, json!({ "data": { "queryScenes": { "scenes": scenes } } }).to_string())
    }

    type Requests = Arc<Mutex<Vec<Value>>>;

    /// Answers requests in order and records what was sent
    fn replies(list: Vec<(u16, String)>) -> (JsonPostProbe, Requests) {
        let sent: Requests = Arc::default();
        let log = Arc::clone(&sent);
        let queue = Arc::new(Mutex::new(VecDeque::from(list)));
        let probe: JsonPostProbe = Box::new(move |_url, _headers, body| {
            log.lock().unwrap().push(serde_json::from_str(&body).unwrap());
            let next = queue.lock().unwrap().pop_front();
            Box::pin(async move { next.ok_or_else(|| "unexpected request".to_string()) })
        });
        (probe, sent)
    }

    fn settings() -> AppSettings {
        let mut s = AppSettings::default();
        s.stashdb_api_key = "key".into();
        s.stashdb_source.request_interval_ms = 0;
        s.theporndb_source.request_interval_ms = 0;
        s
    }

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn open() -> Arc<Mutex<Database>> {
        Arc::new(Mutex::new(Database::new(":memory:").unwrap()))
    }

    /// Insert directly so tests do not share the process-wide check guard
    fn follow(db: &Arc<Mutex<Database>>, name: &str) -> i64 {
        let candidate = FollowCandidate {
            source: SOURCE_STASHDB.into(),
            remote_id: format!("r-{name}"),
            name: name.into(),
            note: String::new(),
        };
        db.lock()
            .unwrap()
            .add_follow(NameKind::Actor, name, "https://stashdb.org/graphql", &candidate)
            .unwrap()
    }

    fn check(
        db: &Arc<Mutex<Database>>,
        list: Vec<(u16, String)>,
    ) -> (FollowCheck, Vec<Value>) {
        let (probe, sent) = replies(list);
        let follows = db.lock().unwrap().list_follows().unwrap();
        let result = run(check_list(db, follows, &settings(), &probe, &web(&[]))).unwrap();
        let sent = sent.lock().unwrap().clone();
        (result, sent)
    }

    fn numbers(db: &Arc<Mutex<Database>>, status: ReleaseStatus) -> Vec<String> {
        let db = db.lock().unwrap();
        db.list_releases(status, &[])
            .unwrap()
            .into_iter()
            .filter_map(|r| r.number)
            .collect()
    }

    #[test]
    fn upgrade_from_v20_adds_tables_and_keeps_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let path = path.to_str().unwrap();
        let db = Database::new(path).unwrap();
        db.insert_file("/m/a.mp4", 1, None).unwrap();
        db.conn
            .execute_batch(
                "DROP TABLE ReleaseFollows; DROP TABLE Releases; DROP TABLE Follows;
                 PRAGMA user_version = 20;",
            )
            .unwrap();
        drop(db);
        let db = Database::new(path).unwrap();
        assert!(db.list_follows().unwrap().is_empty());
        let files: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM Files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 1);
    }

    #[test]
    fn first_check_is_silent_then_only_recent_works_are_new() {
        let db = open();
        follow(&db, "Ada");
        let (first, sent) = check(&db, vec![page(&[scene("a", "AAA-001", "2099-01-01")])]);
        assert_eq!((first.checked, first.added), (1, 0));
        let input = &sent[0]["variables"]["input"];
        assert_eq!(input["performers"]["value"][0], "r-Ada");
        assert_eq!(input["sort"], "DATE");

        let (second, _) = check(
            &db,
            vec![page(&[
                scene("b", "BBB-002", "2099-02-01"),
                scene("a", "AAA-001", "2099-01-01"),
                scene("old", "OLD-003", "2001-01-01"),
                scene("year", "OLD-004", "2001"),
            ])],
        );
        assert_eq!(second.added, 1);
        assert_eq!(numbers(&db, ReleaseStatus::New), ["BBB-002"]);
        let releases = db.lock().unwrap().list_releases(ReleaseStatus::New, &[]).unwrap();
        assert_eq!(releases[0].followed, ["Ada"]);
        assert_eq!(releases[0].links[0].url, "https://stashdb.org/scenes/b");
    }

    /// Requests now always use https, also for follows saved before that
    #[test]
    fn follows_saved_with_the_http_address_keep_working() {
        let db = open();
        let id = follow(&db, "Ada");
        db.lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE Follows SET endpoint = 'http://stashdb.org/graphql' WHERE id = ?1",
                [id],
            )
            .unwrap();
        let (result, _) = check(&db, vec![page(&[])]);
        assert_eq!(result.checked, 1, "{result:?}");
    }

    #[test]
    fn reads_more_pages_only_while_everything_is_new() {
        let db = open();
        follow(&db, "Ada");
        check(&db, vec![page(&[scene("a", "", "2099-01-01")])]);
        let full: Vec<Value> = (0..page_size)
            .map(|i| scene(&format!("n{i}"), "", "2099-03-01"))
            .collect();
        let (result, sent) = check(
            &db,
            vec![page(&full), page(&[scene("a", "", "2099-01-01")])],
        );
        assert_eq!((result.added, sent.len()), (page_size, 2));
        assert_eq!(sent[1]["variables"]["input"]["page"], 2);
    }

    fn full_page(prefix: &str, date: &str) -> Vec<Value> {
        (0..page_size).map(|i| scene(&format!("{prefix}{i}"), "", date)).collect()
    }

    /// The source lists by release date, so a work added late can be on a later page
    #[test]
    fn a_work_added_late_is_found_below_newer_known_works() {
        let db = open();
        follow(&db, "Ada");
        let newest = full_page("n", "2099-03-01");
        let rest = [scene("a", "", "2099-01-01")];
        let (first, sent) = check(&db, vec![page(&newest), page(&rest)]);
        assert_eq!((first.added, sent.len()), (0, 2), "the first check reads as far as later ones");

        let late = [scene("late", "LATE-001", "2099-02-01"), rest[0].clone()];
        let (second, _) = check(&db, vec![page(&newest), page(&late)]);
        assert_eq!(second.added, 1);
        assert_eq!(numbers(&db, ReleaseStatus::New), ["LATE-001"]);
    }

    #[test]
    fn reading_on_stops_at_works_too_old_to_be_news() {
        let db = open();
        follow(&db, "Ada");
        let mut works = full_page("n", "2099-03-01");
        *works.last_mut().unwrap() = scene("old", "", "2001-01-01");
        assert_eq!(check(&db, vec![page(&works)]).1.len(), 1);
        assert_eq!(check(&db, vec![page(&works)]).1.len(), 1);
        // Never more than this, however many recent works there are
        follow(&db, "Bea");
        let pages = (0..9).map(|i| page(&full_page(&format!("p{i}-"), "2099-03-01")));
        let answers = std::iter::once(page(&works)).chain(pages).collect();
        assert_eq!(check(&db, answers).1.len(), 1 + max_pages);
    }

    #[test]
    fn news_already_read_is_kept_when_a_later_page_fails() {
        let db = open();
        follow(&db, "Ada");
        let broken = || (502, String::new());
        let known = full_page("n", "2099-03-01");
        assert_eq!(check(&db, vec![page(&known), broken()]).0.failed, 1);
        assert!(!db.lock().unwrap().list_follows().unwrap()[0].baseline_done);
        check(&db, vec![page(&known), page(&[])]);

        let mut newer = known.clone();
        newer.pop();
        newer.insert(0, scene("new", "", "2099-04-01"));
        let mark = |version: i64| {
            let sql = "UPDATE Follows SET baseline_done = ?1";
            db.lock().unwrap().conn.execute(sql, [version]).unwrap();
        };
        mark(1);
        let (result, _) = check(&db, vec![page(&newer), broken()]);
        assert_eq!((result.added, result.failed), (1, 1));
        let follow = db.lock().unwrap().list_follows().unwrap().remove(0);
        assert!(follow.last_error.is_some());
        assert!(follow.shallow_baseline, "the rest is still unread");

        // The next check does not take the unread rest for news
        let rest = [scene("x", "", "2099-02-01")];
        let (result, _) = check(&db, vec![page(&newer), page(&rest)]);
        assert_eq!((result.added, result.failed), (0, 0));
        assert!(db.lock().unwrap().list_follows().unwrap()[0].last_error.is_none());
    }

    /// Storing the first page alone would make the next check stop there
    #[test]
    fn news_on_a_failed_page_is_reported_once_it_can_be_read() {
        // Followed by an earlier version, and not checked for more than 60 days
        for (version, date) in [(1, "2099-03-01"), (2, "2020-03-01")] {
            let db = open();
            follow(&db, "Ada");
            check(&db, vec![page(&[scene("a", "", "2019-01-01")])]);
            let sql = "UPDATE Follows SET baseline_done = ?1, created_at = '2010-01-01'";
            db.lock().unwrap().conn.execute(sql, [version]).unwrap();

            let newest = full_page("n", date);
            let rest = [scene("x", "", date), scene("a", "", "2019-01-01")];
            let (failed, _) = check(&db, vec![page(&newest), (502, String::new())]);
            assert_eq!(failed.failed, 1);
            let (read, _) = check(&db, vec![page(&newest), page(&rest)]);
            assert_eq!(failed.added + read.added, page_size + 1, "version {version}");
        }
    }

    /// Those follows recorded only the first page, so the rest is not news
    #[test]
    fn a_follow_from_before_does_not_report_what_it_never_read() {
        let db = open();
        follow(&db, "Ada");
        let newest = full_page("n", "2099-03-01");
        check(&db, vec![page(&newest), page(&[])]);
        db.lock().unwrap().conn.execute("UPDATE Follows SET baseline_done = 1", []).unwrap();

        let unread = [scene("x", "", "2099-02-01")];
        assert_eq!(check(&db, vec![page(&newest), page(&unread)]).0.added, 0);
        let late = [scene("late", "", "2099-02-02"), unread[0].clone()];
        assert_eq!(check(&db, vec![page(&newest), page(&late)]).0.added, 1);
    }

    #[test]
    fn one_failure_does_not_stop_others_but_a_refused_key_does() {
        let db = open();
        follow(&db, "Ada");
        follow(&db, "Bea");
        let (result, _) = check(
            &db,
            vec![(500, String::new()), page(&[scene("b", "", "2099-01-01")])],
        );
        assert_eq!((result.checked, result.failed), (1, 1));
        let follows = db.lock().unwrap().list_follows().unwrap();
        assert!(follows[0].last_error.is_some() && !follows[0].baseline_done);
        assert!(follows[1].last_error.is_none());

        let (result, sent) = check(&db, vec![(401, String::new())]);
        assert_eq!((result.failed, sent.len()), (2, 1));
        let follows = db.lock().unwrap().list_follows().unwrap();
        assert!(follows[1].last_error.as_deref().unwrap().contains("API key"));
        // The same failure again is not logged twice
        let logged = || {
            let db = db.lock().unwrap();
            db.conn
                .query_row("SELECT COUNT(*) FROM ErrorLog", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = logged();
        check(&db, vec![(401, String::new())]);
        assert_eq!(logged(), before);
        // A failed first check must still start silently
        let (result, _) = check(
            &db,
            vec![
                page(&[scene("a", "", "2099-01-01")]),
                page(&[scene("b", "", "2099-01-01")]),
            ],
        );
        assert_eq!((result.checked, result.added), (2, 0));
    }

    #[test]
    fn changed_source_url_is_reported_without_a_request() {
        let db = open();
        follow(&db, "Ada");
        let (probe, sent) = replies(vec![]);
        let mut other = settings();
        other.stashdb_url = "https://example.test/graphql".into();
        let follows = db.lock().unwrap().list_follows().unwrap();
        let result = run(check_list(&db, follows, &other, &probe, &web(&[]))).unwrap();
        assert_eq!((result.failed, sent.lock().unwrap().len()), (1, 0));
    }

    #[test]
    fn wanted_list_accepts_typed_numbers_and_marks_owned_files() {
        let db = open();
        let guard = db.lock().unwrap();
        assert_eq!(guard.add_wanted_number(" ssni644 ", &[]).unwrap(), "SSNI-644");
        guard.add_wanted_number("SSNI-644", &[]).unwrap();
        assert!(guard.add_wanted_number(" - ", &[]).is_err());
        let wanted = guard.list_releases(ReleaseStatus::Wanted, &[]).unwrap();
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[0].owned_file_id, None);

        let file = guard.insert_file("/m/[HD1080] ssni-644.mp4", 1, None).unwrap();
        let wanted = guard.list_releases(ReleaseStatus::Wanted, &[]).unwrap();
        assert_eq!(wanted[0].owned_file_id, Some(file));
        guard.update_file_status(file, crate::file_status::missing).unwrap();
        let wanted = guard.list_releases(ReleaseStatus::Wanted, &[]).unwrap();
        assert_eq!(wanted[0].owned_file_id, None);

        guard
            .set_release_status(&[wanted[0].id], ReleaseStatus::Ignored, &[])
            .unwrap();
        assert!(guard.list_releases(ReleaseStatus::Ignored, &[]).unwrap().is_empty());
    }

    #[test]
    fn typed_number_reuses_the_followed_release_and_survives_unfollow() {
        let db = open();
        let id = follow(&db, "Ada");
        check(&db, vec![page(&[])]);
        check(
            &db,
            vec![page(&[
                scene("b", "BBB-002", "2099-02-01"),
                scene("c", "CCC-003", "2099-02-01"),
            ])],
        );
        let guard = db.lock().unwrap();
        assert_eq!(guard.count_new_releases(&[]).unwrap(), 2);
        guard.insert_file("/m/CCC-003.mp4", 1, None).unwrap();
        assert_eq!(guard.count_new_releases(&[]).unwrap(), 1);
        guard.add_wanted_number("bbb002", &[]).unwrap();
        assert!(guard.remove_follow(id).unwrap());
        drop(guard);
        assert_eq!(numbers(&db, ReleaseStatus::Wanted), ["BBB-002"]);
        assert!(numbers(&db, ReleaseStatus::New).is_empty());
    }

    #[test]
    fn saving_waits_while_another_process_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let open = || Database::new(path.to_str().unwrap()).unwrap();
        let db = Arc::new(Mutex::new(open()));
        follow(&db, "Ada");
        let old = page(&[scene("old", "OLD-001", "2099-01-01")]);
        check(&db, vec![old.clone()]);
        let busy = |work: &dyn Fn()| {
            let other = open();
            other.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            let writer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                other.conn.execute_batch("COMMIT").unwrap();
            });
            work();
            writer.join().unwrap();
        };
        let new = scene("new", "NEW-001", "2099-01-02");
        busy(&|| assert_eq!(check(&db, vec![page(&[new.clone()])]).0.added, 1));
        busy(&|| {
            let guard = db.lock().unwrap();
            let id = guard.list_releases(ReleaseStatus::New, &[]).unwrap()[0].id;
            guard.set_release_status(&[id], ReleaseStatus::Wanted, &[]).unwrap();
        });
        assert_eq!(numbers(&db, ReleaseStatus::Wanted), ["NEW-001"]);
    }

    #[test]
    fn a_follow_removed_during_its_check_does_not_stop_the_others() {
        let db = open();
        let gone = follow(&db, "Ada");
        follow(&db, "Bea");
        let follows = db.lock().unwrap().list_follows().unwrap();
        let during = Arc::clone(&db);
        let probe: JsonPostProbe = Box::new(move |_url, _headers, _body| {
            during.lock().unwrap().remove_follow(gone).unwrap();
            Box::pin(async { Ok(page(&[scene("s", "ABC-123", "2099-01-01")])) })
        });
        let result = run(check_list(&db, follows, &settings(), &probe, &web(&[]))).unwrap();
        assert_eq!((result.checked, result.failed), (2, 0));
        let left = db.lock().unwrap().list_follows().unwrap();
        assert_eq!(left.len(), 1);
        assert!(left[0].last_checked_at.is_some(), "Bea was checked");
    }

    #[test]
    fn a_release_links_to_the_box_it_came_from() {
        let link = |endpoint| release_link(SOURCE_STASHDB, "id-1", endpoint).unwrap();
        let public = link(Some("https://stashdb.org/graphql"));
        assert_eq!(public.url, "https://stashdb.org/scenes/id-1");
        assert_eq!((public.name.as_str(), link(None)), ("StashDB", public.clone()));
        let own = link(Some("http://box.test:9999/sub/graphql"));
        assert_eq!(own.url, "http://box.test:9999/sub/scenes/id-1");
        assert_eq!(own.name, "box.test");
        assert_eq!(release_link(SOURCE_MANUAL, "ABC123", Some("https://box.test/graphql")), None);
    }

    /// For tests that take the process-wide check guard
    static TURN: Mutex<()> = Mutex::new(());

    /// Answers with the current text of each address, or fails when it has none
    fn web(pages: &[(&str, String)]) -> JsonGetProbe {
        let pages: HashMap<String, String> =
            pages.iter().map(|(url, body)| (url.to_string(), body.clone())).collect();
        Box::new(move |url, headers| {
            assert!(headers.is_empty(), "no login data goes along");
            let page = pages.get(&url).cloned();
            Box::pin(async move { page.map(|b| (200, b, None)).ok_or("offline".into()) })
        })
    }

    fn rss(name: &str, numbers: &[&str]) -> String {
        let items: String = numbers
            .iter()
            .map(|n| {
                format!(
                    "<item><title>{n} from {name}</title><link>https://{name}/{n}</link>\
                     <pubDate>Sun, 05 Apr 2099 00:00:00 GMT</pubDate></item>"
                )
            })
            .collect();
        format!("<rss><channel><title>{name}</title>{items}</channel></rss>")
    }

    #[test]
    fn a_work_from_several_sources_is_one_card_with_one_decision() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let db = open();
        let (a, b) = ("https://a.test/rss", "https://b.test/rss");
        let none = || web(&[(a, rss("a.test", &["OLD-001"])), (b, rss("b.test", &[]))]);
        for url in [a, b] {
            let feed = run(follow_feed(&db, url, &settings(), &none())).unwrap();
            assert!(feed.feed && feed.last_checked_at.is_some());
        }
        run(follow_feed(&db, a, &settings(), &none())).unwrap_err();
        follow(&db, "Ada");
        let list = |status| db.lock().unwrap().list_releases(status, &[]).unwrap();
        assert!(list(ReleaseStatus::New).is_empty(), "what was there is not news");

        let check = |stash: &[Value], get: JsonGetProbe| {
            let (probe, _) = replies(vec![page(stash)]);
            run(check_follows(&db, &settings(), &probe, &get)).unwrap()
        };
        check(&[], none());
        let both = || {
            web(&[
                (a, rss("a.test", &["ABC-123", "XYZ-009", "OLD-001"])),
                (b, rss("b.test", &["abc-123", "no number"])),
            ])
        };
        // OLD-001 was never shown, so StashDB listing it for Ada is still news
        let stash = [scene("s", "ABC-123", "2099-02-01"), scene("o", "OLD-001", "2099-01-01")];
        let result = check(&stash, both());
        assert_eq!((result.checked, result.failed, result.added), (3, 0, 4));
        let new = list(ReleaseStatus::New);
        assert_eq!(new.len(), 4, "{new:?}");
        let card = new.iter().find(|r| r.number.as_deref() == Some("ABC-123")).unwrap();
        // The catalogue knows the release date; a feed only when it was posted
        assert_eq!(card.title.as_deref(), Some("T s"));
        assert_eq!(card.release_date.as_deref(), Some("2099-02-01"));
        let mut followed = card.followed.clone();
        followed.sort();
        assert_eq!(followed, ["Ada", "a.test", "b.test"]);
        let mut links: Vec<_> = card.links.iter().map(|l| l.name.as_str()).collect();
        links.sort_unstable();
        assert_eq!(links, ["StashDB", "a.test", "b.test"]);

        let mark = |id, status| {
            db.lock().unwrap().set_release_status(&[id], status, &[]).unwrap();
        };
        mark(card.id, ReleaseStatus::Ignored);
        assert_eq!(list(ReleaseStatus::New).len(), 3, "gone from every source");
        // A source added or updated later does not bring it back
        let c = "https://c.test/rss";
        run(follow_feed(&db, c, &settings(), &web(&[(c, rss("c.test", &[]))]))).unwrap();
        let later = web(&[(c, rss("c.test", &["ABC-123", "XYZ-009"]))]);
        let result = check(&[], later);
        assert_eq!((result.failed, result.added), (2, 0));
        let new = list(ReleaseStatus::New);
        assert_eq!(new.len(), 3);
        let card = new.iter().find(|r| r.number.as_deref() == Some("XYZ-009")).unwrap();
        assert_eq!(card.links.len(), 2);

        // Wanted works stay when their feeds go
        mark(card.id, ReleaseStatus::Wanted);
        let feeds = db.lock().unwrap().list_follows().unwrap();
        for feed in feeds.iter().filter(|f| f.feed) {
            db.lock().unwrap().remove_follow(feed.id).unwrap();
        }
        assert_eq!(numbers(&db, ReleaseStatus::Wanted), ["XYZ-009"]);
        assert_eq!(numbers(&db, ReleaseStatus::New), ["OLD-001"], "Ada is still followed");
    }

    #[test]
    fn feeds_need_no_stashdb_and_one_bad_source_does_not_stop_the_rest() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let db = open();
        let bare = AppSettings::default();
        let (good, bad) = ("https://good.test/rss", "https://bad.test/rss");
        let start = web(&[(good, rss("good.test", &[])), (bad, rss("bad.test", &[]))]);
        for url in [bad, good] {
            run(follow_feed(&db, url, &bare, &start)).unwrap();
        }
        let html = "https://page.test/";
        let page = web(&[(html, "<html></html>".into())]);
        run(follow_feed(&db, html, &bare, &page)).unwrap_err();
        follow(&db, "Ada");

        let (probe, sent) = replies(vec![]);
        let get = web(&[(good, rss("good.test", &["ABC-123"]))]);
        let result = run(check_follows(&db, &bare, &probe, &get)).unwrap();
        assert_eq!((result.checked, result.failed, result.added), (1, 2, 1));
        assert!(sent.lock().unwrap().is_empty(), "StashDB is not set up");
        let follows = db.lock().unwrap().list_follows().unwrap();
        assert_eq!(follows.len(), 3, "a page that is no feed is not kept");
        for f in follows {
            assert_eq!(f.last_error.is_none(), f.name == "good.test", "{f:?}");
        }
    }

    #[test]
    fn search_lists_candidates_and_needs_a_key() {
        let body = json!({ "data": { "found": [
            { "id": "1", "name": "Ada", "disambiguation": "JP", "aliases": ["A."] },
            { "id": "2", "name": "Ada", "disambiguation": null, "aliases": [] },
        ] } });
        let (probe, sent) = replies(vec![(200, body.to_string())]);
        let get = web(&[]);
        let found =
            run(search_candidates(NameKind::Actor, " Ada ", &settings(), &probe, &get)).unwrap();
        assert!(found.problems.is_empty(), "ThePornDB is off");
        let found = found.found;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].note, "JP；別名 A.");
        assert_eq!(sent.lock().unwrap()[0]["variables"]["term"], "Ada");
        let bare = AppSettings::default();
        let err = run(search_candidates(NameKind::Actor, "Ada", &bare, &probe, &get)).unwrap_err();
        assert!(err.contains("API key"), "{err}");
    }

    fn both_sources() -> AppSettings {
        let mut s = settings();
        s.theporndb_source.enabled = true;
        s.theporndb_api_token = "token".into();
        s
    }

    /// Answers by path (`jav`, `scenes`, …) and records the addresses asked for
    fn tpdb(answers: Vec<(&'static str, u16, Value)>) -> (JsonGetProbe, Arc<Mutex<Vec<String>>>) {
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = Arc::clone(&asked);
        let probe: JsonGetProbe = Box::new(move |url, headers| {
            assert_eq!(headers, [("Authorization".into(), "Bearer token".into())]);
            let parsed = reqwest::Url::parse(&url).unwrap();
            assert_eq!(parsed.host_str(), Some("api.theporndb.net"));
            log.lock().unwrap().push(url);
            let path = parsed.path().trim_start_matches('/').to_string();
            let page = parsed.query_pairs().find(|(k, _)| k == "page").map(|(_, v)| v.into_owned());
            let nth = page.map_or(0, |p| p.parse::<usize>().unwrap() - 1);
            let reply = answers.iter().filter(|a| a.0 == path).nth(nth);
            let reply = reply.map(|(_, status, body)| (*status, body.to_string(), None));
            Box::pin(async move { reply.ok_or_else(|| "unexpected request".to_string()) })
        });
        (probe, asked)
    }

    fn work(id: &str, sku: Option<&str>, title: &str, date: &str) -> Value {
        json!({ "id": id, "sku": sku, "title": title, "date": date, "site": { "name": "S1" },
                "performers": [{ "_id": 900, "name": "Ada K", "parent": { "_id": 7 } }] })
    }

    fn data(items: &[Value]) -> Value {
        json!({ "data": items })
    }

    fn follow_on_theporndb(db: &Arc<Mutex<Database>>, kind: NameKind, id: &str) {
        let candidate = FollowCandidate {
            source: SOURCE_THEPORNDB.into(),
            remote_id: id.into(),
            name: "Ada".into(),
            note: String::new(),
        };
        db.lock().unwrap().add_follow(kind, "Ada", SOURCE_THEPORNDB, &candidate).unwrap();
    }

    fn check_both(
        db: &Arc<Mutex<Database>>,
        stash: Vec<(u16, String)>,
        get: &JsonGetProbe,
    ) -> FollowCheck {
        let (probe, _) = replies(stash);
        let follows = db.lock().unwrap().list_follows().unwrap();
        run(check_list(db, follows, &both_sources(), &probe, get)).unwrap()
    }

    #[test]
    fn theporndb_lists_both_kinds_and_shares_a_card_with_stashdb() {
        let db = open();
        follow(&db, "Ada");
        follow_on_theporndb(&db, NameKind::Actor, "7");
        let (get, asked) = tpdb(vec![
            ("jav", 200, data(&[work("old", None, "OLD-001 x", "2099-01-01")])),
            ("scenes", 200, data(&[])),
        ]);
        let first = check_both(&db, vec![page(&[])], &get);
        assert_eq!((first.checked, first.failed, first.added), (2, 0, 0));
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2, "{asked:?}");
        for part in ["/jav?", "orderBy=recently_released", "performer_id=7", "page=1", "per_page=25"] {
            assert!(asked[0].contains(part), "{part} missing in {}", asked[0]);
        }

        let (get, _) = tpdb(vec![
            (
                "jav",
                200,
                data(&[
                    // Only the title has the number
                    work("j1", None, "ABC-123 Title", "2099-02-01"),
                    work("j2", Some("XYZ-009"), "Other", "2099-02-02"),
                    work("old", None, "OLD-001 x", "2099-01-01"),
                ]),
            ),
            ("scenes", 200, data(&[work("s1", None, "No Number 77", "2099-02-03")])),
        ]);
        let result = check_both(&db, vec![page(&[scene("s", "ABC-123", "2099-02-01")])], &get);
        assert_eq!((result.checked, result.failed, result.added), (2, 0, 3));
        let guard = db.lock().unwrap();
        let new = guard.list_releases(ReleaseStatus::New, &[]).unwrap();
        assert_eq!(new.len(), 3, "{new:?}");
        assert_eq!((new[0].number.as_deref(), new[0].studio.as_deref()), (None, Some("S1")));
        assert_eq!(new[0].links[0].url, "https://theporndb.net/scenes/s1");
        let card = new.iter().find(|r| r.number.as_deref() == Some("ABC-123")).unwrap();
        let mut links: Vec<_> = card.links.iter().map(|l| (l.name.as_str(), l.url.as_str())).collect();
        links.sort_unstable();
        assert_eq!(
            links,
            [
                ("StashDB", "https://stashdb.org/scenes/s"),
                ("ThePornDB", "https://theporndb.net/jav/j1"),
            ]
        );
        assert_eq!(card.followed, ["Ada"]);

        // A file scraped from ThePornDB marks the work as owned
        let file = guard.insert_file("/m/no-number.mp4", 1, None).unwrap();
        guard
            .conn
            .execute(
                "INSERT INTO ScrapeSourceIds (file_id, source, remote_id)
                 VALUES (?1, 'theporndb', 'scenes/s1')",
                [file],
            )
            .unwrap();
        let new = guard.list_releases(ReleaseStatus::New, &[]).unwrap();
        assert_eq!(new[0].owned_file_id, Some(file));
    }

    #[test]
    fn theporndb_reads_more_pages_only_while_everything_is_new() {
        let db = open();
        follow_on_theporndb(&db, NameKind::Actor, "7");
        let known = work("a", None, "", "2099-01-01");
        let empty = ("scenes", 200, data(&[]));
        let (get, _) = tpdb(vec![("jav", 200, data(&[known.clone()])), empty.clone()]);
        check_both(&db, vec![], &get);
        let full: Vec<Value> = (0..theporndb_page_size)
            .map(|i| work(&format!("n{i}"), None, "", "2099-03-01"))
            .collect();
        let (get, asked) =
            tpdb(vec![("jav", 200, data(&full)), ("jav", 200, data(&[known])), empty]);
        assert_eq!(check_both(&db, vec![], &get).added, theporndb_page_size);
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    #[test]
    fn one_catalogue_failing_leaves_the_other_alone() {
        let answers = |status| vec![("jav", status, data(&[])), ("scenes", status, data(&[]))];
        let db = open();
        follow(&db, "Ada");
        follow_on_theporndb(&db, NameKind::Actor, "7");
        follow_on_theporndb(&db, NameKind::Studio, "8");

        let (get, asked) = tpdb(answers(401));
        let result = check_both(&db, vec![page(&[])], &get);
        assert_eq!((result.checked, result.failed), (1, 2));
        assert_eq!(asked.lock().unwrap().len(), 1, "a refused token is not tried again");
        let failed = |source: &str| {
            let follows = db.lock().unwrap().list_follows().unwrap();
            follows.into_iter().find(|f| f.source == source).unwrap().last_error
        };
        assert!(failed(SOURCE_THEPORNDB).unwrap().contains("ThePornDB"));
        assert_eq!(failed(SOURCE_STASHDB), None);

        let (get, _) = tpdb(answers(200));
        let result = check_both(&db, vec![(401, String::new())], &get);
        assert_eq!((result.checked, result.failed), (2, 1));
        assert!(failed(SOURCE_STASHDB).unwrap().contains("StashDB"));
        assert_eq!(failed(SOURCE_THEPORNDB), None);
    }

    #[test]
    fn theporndb_answers_that_make_no_sense_are_failures_not_news() {
        let stranger = json!({ "id": "x", "title": "X", "date": "2099-01-01",
            "site": { "id": 1, "name": "Else" }, "performers": [{ "_id": 1, "name": "Bea" }] });
        for (kind, body) in [
            (NameKind::Actor, data(&[stranger.clone()])),
            (NameKind::Studio, data(&[stranger])),
            (NameKind::Actor, json!({ "message": "moved" })),
        ] {
            let db = open();
            follow_on_theporndb(&db, kind, "7");
            let (get, _) = tpdb(vec![("jav", 200, body), ("scenes", 200, data(&[]))]);
            let result = check_both(&db, vec![], &get);
            assert_eq!((result.checked, result.failed), (0, 1), "{kind:?}");
            assert!(!db.lock().unwrap().list_follows().unwrap()[0].baseline_done);
        }
        // Works of a site below the followed one count
        let db = open();
        follow_on_theporndb(&db, NameKind::Studio, "7");
        let below = json!({ "id": "x", "title": "X", "site": { "id": 1, "name": "Sub", "parent_id": 7 } });
        let (get, asked) = tpdb(vec![("jav", 200, data(&[below])), ("scenes", 200, data(&[]))]);
        assert_eq!(check_both(&db, vec![], &get).checked, 1);
        assert!(asked.lock().unwrap()[0].contains("site_id=7"));
    }

    #[test]
    fn search_asks_every_catalogue_that_is_set_up() {
        let stash = json!({ "data": { "found": [{ "id": "1", "name": "Ada" }] } }).to_string();
        let people = data(&[json!({ "id": "uuid", "_id": 7, "name": "Ada", "disambiguation": "2005",
            "aliases": ["A."] })]);
        let search = |settings: &AppSettings, stash: (u16, String), get: &JsonGetProbe| {
            let (probe, _) = replies(vec![stash]);
            run(search_candidates(NameKind::Actor, "Ada & B", settings, &probe, get))
        };
        let (get, asked) = tpdb(vec![("performers", 200, people)]);
        let result = search(&both_sources(), (200, stash.clone()), &get).unwrap();
        let ids: Vec<_> =
            result.found.iter().map(|c| (c.source.as_str(), c.remote_id.as_str())).collect();
        assert_eq!(ids, [("stashdb", "1"), ("theporndb", "7")]);
        assert_eq!(result.found[1].note, "2005；別名 A.");
        assert!(asked.lock().unwrap()[0].contains("q=Ada+%26+B&"));

        // One failing source is reported beside what the other found
        let result = search(&both_sources(), (401, String::new()), &get).unwrap();
        assert_eq!((result.found.len(), result.problems.len()), (1, 1));
        let (down, _) = tpdb(vec![]);
        let err = search(&both_sources(), (401, String::new()), &down).unwrap_err();
        assert!(err.contains("StashDB") && err.contains("ThePornDB"), "{err}");

        // ThePornDB alone is enough
        let mut only = both_sources();
        only.stashdb_api_key.clear();
        let (probe, sent) = replies(vec![]);
        let result = run(search_candidates(NameKind::Actor, "Ada", &only, &probe, &get)).unwrap();
        assert_eq!((result.found.len(), sent.lock().unwrap().len()), (1, 0));
    }
}
