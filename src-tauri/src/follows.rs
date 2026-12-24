//! Follow actors / studios, list their new releases and keep a wanted list (#78)
//!
//! Only reads public catalogue data through the user's own StashDB-compatible
//! API key. Nothing here downloads a video or touches files on disk.

use crate::database::{scrape_source_public_url, Database};
use crate::name_aliases::NameKind;
use crate::number_rules::{NumberFinder, NumberRule};
use crate::scraper::{
    normalize_stashdb_graphql_url, stashdb_graphql, JsonPostProbe, SourceFailure,
};
use crate::settings::AppSettings;
use rusqlite::{params, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(non_upper_case_globals)]
const source_stashdb: &str = "stashdb";
#[allow(non_upper_case_globals)]
const source_manual: &str = "manual";
#[allow(non_upper_case_globals)]
const page_size: usize = 50;
#[allow(non_upper_case_globals)]
const max_pages: usize = 4;
#[allow(non_upper_case_globals)]
const error_log_category: &str = "follow";

/// A person or studio found on the source, shown when the name is ambiguous
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FollowCandidate {
    pub remote_id: String,
    pub name: String,
    /// Disambiguation, aliases or parent studio
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Follow {
    pub id: i64,
    pub kind: NameKind,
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
    pub url: Option<String>,
    /// Library file that already is this release
    pub owned_file_id: Option<i64>,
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
}

fn db_error(err: rusqlite::Error) -> String {
    format!("追蹤資料處理失敗: {err}")
}

/// `ssni-644` and `SSNI644` are the same number
fn number_key(number: &str) -> String {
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
                Ok(Follow {
                    id: row.get(0)?,
                    kind: match row.get::<_, String>(1)?.as_str() {
                        "studio" => NameKind::Studio,
                        _ => NameKind::Actor,
                    },
                    name: row.get(2)?,
                    remote_id: row.get(3)?,
                    remote_name: row.get(4)?,
                    last_checked_at: row.get(5)?,
                    last_error: row.get(6)?,
                    endpoint: row.get(7)?,
                    baseline_done: row.get(8)?,
                })
            })?
            .collect::<SqliteResult<Vec<_>>>()?;
        // A later alias merge renames the person in the library
        for follow in &mut follows {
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

    /// Save one successful check; returns how many releases are news
    fn store_check(
        &self,
        follow_id: i64,
        scenes: &[RemoteScene],
        baseline: bool,
    ) -> SqliteResult<usize> {
        let tx = self.conn.unchecked_transaction()?;
        // Old works that were only catalogued later are not news
        let floor: String = self.conn.query_row(
            "SELECT date(created_at, '-60 days') FROM Follows WHERE id = ?1",
            [follow_id],
            |row| row.get(0),
        )?;
        let mut added = 0;
        for scene in scenes {
            let recent = scene.release_date.as_deref().is_none_or(|date| {
                // Partial dates such as `2026` compare on their own length
                floor.get(..date.len()).is_none_or(|floor| date >= floor)
            });
            let status = if baseline || !recent { "baseline" } else { "new" };
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO Releases
                    (source, remote_id, code, title, studio, release_date, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    source_stashdb,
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
                        source_stashdb,
                        scene.remote_id,
                        scene.code,
                        scene.title,
                        scene.studio,
                        scene.release_date
                    ],
                )?;
            } else if status == "new" {
                added += 1;
            }
            self.conn.execute(
                "INSERT OR IGNORE INTO ReleaseFollows (release_id, follow_id)
                 SELECT id, ?3 FROM Releases WHERE source = ?1 AND remote_id = ?2",
                params![source_stashdb, scene.remote_id, follow_id],
            )?;
        }
        self.conn.execute(
            "UPDATE Follows SET baseline_done = 1, last_checked_at = CURRENT_TIMESTAMP,
                last_error = NULL WHERE id = ?1",
            [follow_id],
        )?;
        tx.commit()?;
        Ok(added)
    }

    fn store_check_error(&self, follow_id: i64, message: &str) -> SqliteResult<()> {
        self.conn.execute(
            "UPDATE Follows SET last_checked_at = CURRENT_TIMESTAMP, last_error = ?2
             WHERE id = ?1",
            params![follow_id, message],
        )?;
        Ok(())
    }

    fn release_is_known(&self, remote_id: &str) -> SqliteResult<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM Releases WHERE source = ?1 AND remote_id = ?2)",
            params![source_stashdb, remote_id],
            |row| row.get(0),
        )
    }

    /// Files already in the library, by StashDB id and by number
    fn owned_index(&self, finder: &NumberFinder) -> SqliteResult<OwnedIndex> {
        let mut index = OwnedIndex::default();
        let mut stmt = self.conn.prepare(
            "SELECT s.remote_id, s.file_id FROM ScrapeSourceIds s
             JOIN Files f ON f.id = s.file_id
             WHERE s.source = ?1 AND f.status <> ?2",
        )?;
        let missing = crate::file_status::missing;
        for row in stmt.query_map(params![source_stashdb, missing], |row| {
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
        let mut followed: HashMap<i64, Vec<String>> = HashMap::new();
        let names: HashMap<i64, String> = self
            .list_follows()?
            .into_iter()
            .map(|f| (f.id, f.name))
            .collect();
        let mut stmt = self.conn.prepare(
            "SELECT rf.release_id, rf.follow_id FROM ReleaseFollows rf
             JOIN Releases r ON r.id = rf.release_id WHERE r.status = ?1",
        )?;
        for row in stmt.query_map([status.as_str()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })? {
            let (release_id, follow_id) = row?;
            if let Some(name) = names.get(&follow_id) {
                followed.entry(release_id).or_default().push(name.clone());
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, source, remote_id, code, title, studio, release_date
             FROM Releases WHERE status = ?1
             ORDER BY release_date DESC, id DESC",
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
        Ok(rows
            .into_iter()
            .map(|(id, source, remote_id, code, title, studio, release_date)| {
                let manual = source == source_manual;
                // Studios may use any code, so only real numbers match by name
                let number = match &code {
                    Some(code) if manual => Some(code.clone()),
                    Some(code) => finder.find(code).map(|m| m.number),
                    None => None,
                };
                let owned_file_id = owned.remote.get(&remote_id).copied().or_else(|| {
                    owned.numbers.get(&number_key(number.as_deref()?)).copied()
                });
                Release {
                    id,
                    number: number.or(code),
                    title,
                    studio,
                    release_date,
                    followed: followed.remove(&id).unwrap_or_default(),
                    url: scrape_source_public_url(&source, &remote_id),
                    owned_file_id,
                }
            })
            .collect())
    }

    /// New releases that are not in the library yet, for the sidebar
    pub fn count_new_releases(&self, rules: &[NumberRule]) -> SqliteResult<usize> {
        Ok(self
            .list_releases(ReleaseStatus::New, rules)?
            .iter()
            .filter(|r| r.owned_file_id.is_none())
            .count())
    }

    pub fn set_release_status(&self, ids: &[i64], status: ReleaseStatus) -> SqliteResult<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let mut changed = 0;
        for id in ids {
            // A typed-in number exists only while it is wanted
            changed += if status == ReleaseStatus::Wanted {
                0
            } else {
                self.conn.execute(
                    "DELETE FROM Releases WHERE id = ?1 AND source = ?2",
                    params![id, source_manual],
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
                .set_release_status(&[id], ReleaseStatus::Wanted)
                .map(|_| ()),
            None => self
                .conn
                .execute(
                    "INSERT INTO Releases (source, remote_id, code, status)
                     VALUES (?1, ?2, ?3, 'wanted')",
                    params![source_manual, key, number],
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

fn ensure_source_ready(settings: &AppSettings) -> Result<(), String> {
    if !settings.stashdb_source.enabled {
        return Err("StashDB 來源已停用，請到設定的「刮削來源」開啟".into());
    }
    if settings.stashdb_api_key.trim().is_empty() {
        return Err("尚未設定 StashDB API key，請到設定的「刮削來源」填寫".into());
    }
    Ok(())
}

pub async fn search_candidates(
    kind: NameKind,
    name: &str,
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> Result<Vec<FollowCandidate>, String> {
    ensure_source_ready(settings)?;
    let query = match kind {
        NameKind::Actor => search_actor_query,
        NameKind::Studio => search_studio_query,
    };
    let data = stashdb_graphql(settings, probe, query, json!({ "term": name.trim() }))
        .await
        .map_err(|e| user_message(&e))?;
    let found = data["found"]
        .as_array()
        .ok_or("StashDB 回傳的格式無法辨識")?;
    Ok(found
        .iter()
        .filter_map(|item| {
            let mut notes: Vec<String> = Vec::new();
            notes.extend(text(item, "/disambiguation"));
            notes.extend(text(item, "/parent/name").map(|p| format!("隸屬 {p}")));
            let aliases: Vec<&str> = item["aliases"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).take(5).collect())
                .unwrap_or_default();
            if !aliases.is_empty() {
                notes.push(format!("別名 {}", aliases.join("、")));
            }
            Some(FollowCandidate {
                remote_id: text(item, "/id")?,
                name: text(item, "/name")?,
                note: notes.join("；"),
            })
        })
        .collect())
}

fn user_message(err: &SourceFailure) -> String {
    match err.http_status {
        Some(401 | 403) => "StashDB 拒絕存取，請確認 API key".into(),
        Some(429) => "StashDB 要求放慢查詢，請稍後再試".into(),
        _ => err.message.clone(),
    }
}

async fn fetch_scenes(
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
            SourceFailure::new(source_stashdb, "StashDB 回傳的格式無法辨識", false)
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
            })
        })
        .collect())
}

fn lock(db: &Arc<Mutex<Database>>) -> Result<std::sync::MutexGuard<'_, Database>, String> {
    db.lock().map_err(|e| format!("Database lock error: {e}"))
}

async fn pause(settings: &AppSettings) {
    tokio::time::sleep(Duration::from_millis(
        settings.stashdb_source.request_interval_ms,
    ))
    .await;
}

/// Check one follow without holding the DB lock during requests
async fn check_one(
    db: &Arc<Mutex<Database>>,
    follow: &Follow,
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> Result<Result<usize, SourceFailure>, String> {
    let mut scenes = Vec::new();
    for page in 1..=max_pages {
        if page > 1 {
            pause(settings).await;
        }
        let batch = match fetch_scenes(follow, page, settings, probe).await {
            Ok(batch) => batch,
            Err(e) => return Ok(Err(e)),
        };
        let full = batch.len() == page_size;
        let mut all_unknown = true;
        {
            let guard = lock(db)?;
            for scene in &batch {
                if guard.release_is_known(&scene.remote_id).map_err(db_error)? {
                    all_unknown = false;
                    break;
                }
            }
        }
        scenes.extend(batch);
        // The first check only records what exists; later ones read on while
        // a whole page is new
        if !follow.baseline_done || !full || !all_unknown {
            break;
        }
    }
    lock(db)?
        .store_check(follow.id, &scenes, !follow.baseline_done)
        .map(Ok)
        .map_err(db_error)
}

#[allow(non_upper_case_globals)]
static check_running: AtomicBool = AtomicBool::new(false);

struct CheckGuard;

impl CheckGuard {
    fn acquire() -> Result<Self, String> {
        if check_running.swap(true, Ordering::AcqRel) {
            return Err("正在檢查新作，請稍候".into());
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
) -> Result<FollowCheck, String> {
    ensure_source_ready(settings)?;
    let _running = CheckGuard::acquire()?;
    let follows = lock(db)?.list_follows().map_err(db_error)?;
    check_list(db, follows, settings, probe).await
}

async fn check_list(
    db: &Arc<Mutex<Database>>,
    follows: Vec<Follow>,
    settings: &AppSettings,
    probe: &JsonPostProbe,
) -> Result<FollowCheck, String> {
    let endpoint = normalize_stashdb_graphql_url(&settings.stashdb_url);
    let mut result = FollowCheck::default();
    // Set once the source itself refuses us, so the rest are not tried
    let mut stopped: Option<String> = None;
    let mut requested = false;
    for follow in follows {
        let outcome = if normalize_stashdb_graphql_url(&follow.endpoint) != endpoint {
            Err("StashDB 網址已變更，請取消後重新追蹤".to_string())
        } else if let Some(message) = &stopped {
            Err(message.clone())
        } else {
            if requested {
                pause(settings).await;
            }
            requested = true;
            check_one(db, &follow, settings, probe).await?.map_err(|e| {
                let message = user_message(&e);
                if matches!(e.http_status, Some(401 | 403 | 429)) {
                    stopped = Some(message.clone());
                }
                message
            })
        };
        match outcome {
            Ok(added) => {
                result.checked += 1;
                result.added += added;
            }
            Err(message) => {
                result.failed += 1;
                let guard = lock(db)?;
                guard
                    .store_check_error(follow.id, &message)
                    .map_err(db_error)?;
                // Repeating the same failure every day would bury other errors
                if follow.last_error.as_deref() != Some(message.as_str()) {
                    let line = format!("檢查「{}」的新作失敗：{message}", follow.name);
                    guard
                        .insert_error_log(error_log_category, None, None, &line, None)
                        .map_err(db_error)?;
                }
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
) -> Result<Follow, String> {
    ensure_source_ready(settings)?;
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
    let endpoint = normalize_stashdb_graphql_url(&settings.stashdb_url);
    let id = lock(db)?
        .add_follow(kind, name, &endpoint, candidate)
        .map_err(db_error)?;
    check_list(db, vec![find(id)?], settings, probe).await?;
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
    tauri::async_runtime::block_on(check_follows(db, &settings, &probe)).map(|_| ())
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
        let result = run(check_list(db, follows, &settings(), &probe)).unwrap();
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
        assert_eq!(releases[0].url.as_deref(), Some("https://stashdb.org/scenes/b"));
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
        let result = run(check_list(&db, follows, &other, &probe)).unwrap();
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
            .set_release_status(&[wanted[0].id], ReleaseStatus::Ignored)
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
    fn search_lists_candidates_and_needs_a_key() {
        let body = json!({ "data": { "found": [
            { "id": "1", "name": "Ada", "disambiguation": "JP", "aliases": ["A."] },
            { "id": "2", "name": "Ada", "disambiguation": null, "aliases": [] },
        ] } });
        let (probe, sent) = replies(vec![(200, body.to_string())]);
        let found = run(search_candidates(NameKind::Actor, " Ada ", &settings(), &probe)).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].note, "JP；別名 A.");
        assert_eq!(sent.lock().unwrap()[0]["variables"]["term"], "Ada");
        let bare = AppSettings::default();
        let err = run(search_candidates(NameKind::Actor, "Ada", &bare, &probe)).unwrap_err();
        assert!(err.contains("API key"), "{err}");
    }
}
