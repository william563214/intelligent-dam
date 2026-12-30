//! `idam`: search, small edits and organizing from a terminal (#87, ADR 0001).
//!
//! Scanning, scraping and deleting are deliberately not offered. Moving files needs
//! a typed answer at a terminal and the app closed, so two programs never move at once.

use crate::batch_organize::{self, OrganizeExecutePlanItem, OrganizePreviewItem};
use crate::database::{
    BatchEditFilesMetadataRequest, CollectionEditMode, CollectionEditOp, Database,
};
use crate::follows::{self, Follow, FollowCandidate, Release, ReleaseStatus};
use crate::mcp_server::{self, db_error, parse};
use crate::name_aliases::NameKind;
use crate::scraper::JsonPostProbe;
use crate::settings::{AppSettings, SettingsStore};
use crate::theporndb::JsonGetProbe;
use fs4::{FileExt, TryLockError};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HELP: &str = "\
idam：在終端機查詢與整理片庫

  idam search [文字]              搜尋影片
      --tag 名稱、--actor 名稱（可重複）、--studio 名稱
      --min-rating 1-5、--unrated、--unplayed、--page 頁數
  idam show <影片編號>            影片詳情
  idam health                     健康報告
  idam tag <標籤> <影片編號>…     加上標籤

  idam follows                    追蹤清單
  idam follow actor|studio <名稱> [--pick 來源:編號]
  idam follow feed <RSS 網址>
  idam unfollow <追蹤編號>
  idam check                      立即檢查新作
  idam new                        新作
  idam want [番號 | --id 作品編號]  想要清單；給番號或編號就加入
  idam ignore <作品編號>          從新作或想要清單移除

  idam organize [影片編號…]        預覽整理，不搬移（不給編號就是全部）
  idam organize apply [影片編號…]  搬移檔案，需先關閉應用程式
  idam organize undo              還原上一批，需先關閉應用程式

共用選項：--json 輸出 JSON、--data-dir <資料夾> 指定應用程式資料目錄
掃描、刮削與刪除請在應用程式內操作。";

/// Asks a question and returns what the person typed
type Ask<'a> = &'a mut dyn FnMut(&str) -> Result<String, String>;

/// Held by the app while it runs, and by `idam` while it moves files
pub(crate) fn lock_library(data_dir: &Path) -> std::io::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir.join("idam.lock"))?;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Returns the exit code
pub fn main(args: Vec<String>) -> i32 {
    let result = run(args, &mut std::io::stdout(), &mut |question| {
        if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
            return Err("搬移檔案需要有人在終端機確認，不能從其他程式或管線執行".into());
        }
        let mut answer = String::new();
        eprint!("{question}");
        std::io::stdin().read_line(&mut answer).map_err(|e| format!("讀取輸入失敗: {e}"))?;
        Ok(answer)
    });
    match result {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn run(mut args: Vec<String>, out: &mut dyn Write, ask: Ask) -> Result<(), String> {
    let json = take_flag(&mut args, "--json");
    let data_dir = match take_value(&mut args, "--data-dir")? {
        Some(dir) => PathBuf::from(dir),
        None => default_data_dir()?,
    };
    if args.is_empty() || ["help", "--help", "-h"].contains(&args[0].as_str()) {
        return print(out, HELP);
    }
    let command = args.remove(0);
    let mut cli = Cli { data_dir, json, out };
    match command.as_str() {
        "search" => cli.search(args),
        "show" => cli.show(args),
        "health" => cli.health(args),
        "tag" => cli.tag(args),
        "follows" => cli.follows(args),
        "follow" => cli.follow(args),
        "unfollow" => cli.unfollow(args),
        "check" => cli.check(args),
        "new" => cli.releases(args, ReleaseStatus::New),
        "want" => cli.want(args),
        "ignore" => cli.ignore(args),
        "organize" => cli.organize(args, ask),
        _ => Err(format!("沒有「{command}」這個指令，輸入 idam help 查看用法")),
    }
}

/// The folder the app itself uses
fn default_data_dir() -> Result<PathBuf, String> {
    let config: Value = serde_json::from_str(include_str!("../tauri.conf.json"))
        .map_err(|e| e.to_string())?;
    dirs::data_dir()
        .zip(config["identifier"].as_str())
        .map(|(base, identifier)| base.join(identifier))
        .ok_or_else(|| "找不到應用程式資料目錄，請用 --data-dir 指定".into())
}

fn print(out: &mut dyn Write, text: impl std::fmt::Display) -> Result<(), String> {
    writeln!(out, "{text}").map_err(|e| format!("輸出失敗: {e}"))
}

fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    let before = args.len();
    args.retain(|arg| arg != name);
    args.len() < before
}

fn take_value(args: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(at) = args.iter().position(|arg| arg == name) else {
        return Ok(None);
    };
    args.remove(at);
    if at == args.len() {
        return Err(format!("{name} 後面需要一個值"));
    }
    Ok(Some(args.remove(at)))
}

/// What is left after the options; a mistyped option must not pass for text
fn plain(args: Vec<String>) -> Result<Vec<String>, String> {
    match args.iter().find(|arg| arg.starts_with("--")) {
        Some(option) => Err(format!("不支援的選項 {option}")),
        None => Ok(args),
    }
}

fn number<T: std::str::FromStr>(text: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("「{text}」不是有效的數字"))
}

fn numbers(args: Vec<String>) -> Result<Vec<i64>, String> {
    plain(args)?.iter().map(|text| number(text)).collect()
}

fn single(args: Vec<String>, what: &str) -> Result<String, String> {
    match <[String; 1]>::try_from(plain(args)?) {
        Ok([one]) => Ok(one),
        Err(_) => Err(format!("請給一個{what}")),
    }
}

fn nothing(args: Vec<String>) -> Result<(), String> {
    match plain(args)?.first() {
        Some(extra) => Err(format!("多餘的參數「{extra}」")),
        None => Ok(()),
    }
}

/// Joins texts and lists of texts; empty when there is nothing
fn words(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(words).collect::<Vec<_>>().join("、"),
        other => other.to_string(),
    }
}

fn line(parts: &[String]) -> String {
    let parts: Vec<&str> = parts.iter().map(String::as_str).filter(|p| !p.is_empty()).collect();
    parts.join("｜")
}

fn source_note(candidate: &FollowCandidate) -> String {
    let id = format!("{}:{}", candidate.source, candidate.remote_id);
    line(&[id, candidate.name.clone(), candidate.note.clone()])
}

/// Only a single exact match on a source is certain
fn split_certain(
    name: &str,
    found: Vec<FollowCandidate>,
) -> (Vec<FollowCandidate>, Vec<FollowCandidate>) {
    let certain: Vec<bool> = found
        .iter()
        .map(|c| {
            c.name.to_lowercase() == name.to_lowercase()
                && found.iter().filter(|other| other.source == c.source).count() == 1
        })
        .collect();
    let (yes, no): (Vec<_>, Vec<_>) = found.into_iter().zip(certain).partition(|(_, ok)| *ok);
    let strip = |list: Vec<(FollowCandidate, bool)>| list.into_iter().map(|(c, _)| c).collect();
    (strip(yes), strip(no))
}

fn outcome_text(item: &OrganizePreviewItem) -> String {
    let reason = match item.outcome.as_str() {
        "collision" => "目的地已有檔案",
        "missing" => "檔案不在磁碟上",
        "blocked" => "目前不能整理",
        _ => "無法整理",
    };
    let detail = item.detail.as_deref().unwrap_or("");
    format!("  #{} {}\n     {reason}（{detail}）", item.file_id, item.src_path)
}

struct Cli<'a> {
    data_dir: PathBuf,
    json: bool,
    out: &'a mut dyn Write,
}

impl Cli<'_> {
    fn db(&self) -> Result<Database, String> {
        Database::open_existing(&self.data_dir.join("intelligent_dam.db"))
    }

    /// Unreadable settings stop here: moving files by default rules would surprise
    fn settings(&self) -> Result<AppSettings, String> {
        SettingsStore::new(&self.data_dir)
            .read_file()
            .map_err(|e| format!("設定檔無法讀取: {e:#}"))
    }

    fn show_result(&mut self, value: &Value, text: impl FnOnce(&Value) -> String) -> Result<(), String> {
        if self.json {
            print(self.out, value)
        } else {
            print(self.out, text(value))
        }
    }

    fn search(&mut self, mut args: Vec<String>) -> Result<(), String> {
        let mut many = |name: &str| -> Result<Vec<String>, String> {
            let mut all = Vec::new();
            while let Some(value) = take_value(&mut args, name)? {
                all.push(value);
            }
            Ok(all)
        };
        let (tags, actors) = (many("--tag")?, many("--actor")?);
        let studio = take_value(&mut args, "--studio")?;
        let min_rating = take_value(&mut args, "--min-rating")?;
        let min_rating = min_rating.map(|n| number::<i64>(&n)).transpose()?;
        let page = take_value(&mut args, "--page")?.map(|n| number::<u32>(&n)).transpose()?;
        let unrated = take_flag(&mut args, "--unrated").then_some(true);
        let played = take_flag(&mut args, "--unplayed").then_some(false);
        let text = plain(args)?.join(" ");
        let query = json!({
            "filters": {
                "text": (!text.is_empty()).then_some(text), "tags": tags, "actors": actors,
                "studio": studio, "minRating": min_rating, "unrated": unrated, "played": played,
            },
            "page": page,
        });
        let found = mcp_server::search_library(&self.db()?, parse(query)?)?;
        self.show_result(&found, |found| {
            let mut text = format!(
                "共 {} 部（第 {} 頁，每頁 {} 部）",
                found["total"], found["page"], found["limit"]
            );
            for video in found["videos"].as_array().into_iter().flatten() {
                let title = ["title", "studio", "actors", "fileName"].map(|key| words(&video[key]));
                text += &format!("\n  #{} {}", video["id"], line(&title));
            }
            text
        })
    }

    fn show(&mut self, args: Vec<String>) -> Result<(), String> {
        let id = number(&single(args, "影片編號")?)?;
        let db = self.db()?;
        let mut video = mcp_server::get_video(&db, mcp_server::IdArgs { id })?;
        video["path"] = json!(db.library_path(Some(id)).map_err(db_error)?);
        self.show_result(&video, |video| {
            let size = |key: &str| video[key].as_i64().unwrap_or(0);
            let picture = (size("width") > 0).then(|| format!("{}×{}", size("width"), size("height")));
            let missing = video["status"] == crate::file_status::missing;
            [
                ("編號", words(&video["id"])),
                ("標題", words(&video["title"])),
                ("位置", words(&video["path"])),
                ("片商", words(&video["studio"])),
                ("演員", words(&video["actors"])),
                ("標籤", words(&video["tags"])),
                ("評分", words(&video["rating"])),
                ("發行日期", words(&video["releaseDate"])),
                ("片長（分）", words(&video["durationMinutes"])),
                ("解析度", picture.unwrap_or_default()),
                ("大小（MB）", words(&video["sizeMb"])),
                ("播放次數", words(&video["playCount"])),
                ("注意", if missing { "檔案不在磁碟上".into() } else { String::new() }),
                ("簡介", words(&video["summary"])),
            ]
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(label, value)| format!("{label}：{value}"))
            .collect::<Vec<_>>()
            .join("\n")
        })
    }

    fn health(&mut self, args: Vec<String>) -> Result<(), String> {
        nothing(args)?;
        let report = mcp_server::health_report(&self.db()?)?;
        self.show_result(&report, |report| {
            let mut text = format!("共 {} 部影片", report["total"]);
            for (key, count) in report["problems"].as_object().into_iter().flatten() {
                let label = match key.as_str() {
                    "missingCover" => "缺封面",
                    "missingDetails" => "缺影片資料",
                    "missingPreview" => "缺預覽圖",
                    "lowQuality" => "畫質偏低",
                    "unreadable" => "無法讀取影音資訊",
                    "missingFile" => "檔案不在磁碟上",
                    "suspectedDuplicate" => "疑似重複",
                    other => other,
                };
                text += &format!("\n  {label}：{count}");
            }
            text
        })
    }

    fn tag(&mut self, args: Vec<String>) -> Result<(), String> {
        let mut args = plain(args)?;
        if args.len() < 2 {
            return Err("用法：idam tag <標籤> <影片編號>…".into());
        }
        let name = args.remove(0);
        let file_ids = numbers(args)?;
        let db = self.db()?;
        for id in &file_ids {
            if db.library_path(Some(*id)).map_err(db_error)?.is_none() {
                return Err(format!("找不到影片 #{id}，沒有加上任何標籤"));
            }
        }
        // Recorded like a batch edit made in the app, and undone the same way
        let request = BatchEditFilesMetadataRequest {
            file_ids,
            tags: Some(CollectionEditOp { mode: CollectionEditMode::Add, names: vec![name] }),
            ..Default::default()
        };
        let result = db
            .batch_edit_files_metadata(&request)
            .map_err(|e| format!("加上標籤失敗: {e}"))?;
        self.show_result(&json!({ "changed": result.tags_changed }), |value| {
            format!("已為 {} 部影片加上標籤", value["changed"])
        })
    }

    fn follows(&mut self, args: Vec<String>) -> Result<(), String> {
        nothing(args)?;
        let follows = self.db()?.list_follows().map_err(db_error)?;
        self.show_result(&json!(follows), |_| {
            let rows: Vec<String> = follows.iter().map(follow_text).collect();
            if rows.is_empty() { "還沒有追蹤對象".into() } else { rows.join("\n") }
        })
    }

    fn follow(&mut self, mut args: Vec<String>) -> Result<(), String> {
        let pick = take_value(&mut args, "--pick")?;
        let mut args = plain(args)?;
        let usage = "用法：idam follow actor|studio <名稱>，或 idam follow feed <網址>";
        if args.len() < 2 {
            return Err(usage.into());
        }
        let kind = args.remove(0);
        let name = args.join(" ");
        let settings = self.settings()?;
        let db = Arc::new(Mutex::new(self.db()?));
        let (probe, get) = probes()?;
        let runtime = runtime()?;
        let kind = match kind.as_str() {
            "actor" => NameKind::Actor,
            "studio" => NameKind::Studio,
            "feed" => {
                let feed = follows::follow_feed(&db, &name, &settings, &get);
                let followed = runtime.block_on(feed)?;
                return self.show_result(&json!([followed]), |_| follow_text(&followed));
            }
            _ => return Err(usage.into()),
        };
        runtime.block_on(self.follow_name(&db, kind, &name, pick, &settings, &probe, &get))
    }

    #[allow(clippy::too_many_arguments)]
    async fn follow_name(
        &mut self,
        db: &Arc<Mutex<Database>>,
        kind: NameKind,
        name: &str,
        pick: Option<String>,
        settings: &AppSettings,
        probe: &JsonPostProbe,
        get: &JsonGetProbe,
    ) -> Result<(), String> {
        let result = follows::search_candidates(kind, name, settings, probe, get).await?;
        let (chosen, unclear) = match &pick {
            Some(pick) => {
                let same = |c: &FollowCandidate| *pick == format!("{}:{}", c.source, c.remote_id);
                (result.found.into_iter().filter(same).collect(), vec![])
            }
            None => split_certain(name, result.found),
        };
        let (mut followed, mut problems) = (Vec::new(), result.problems);
        for candidate in &chosen {
            match follows::follow_candidate(db, kind, name, candidate, settings, probe, get).await {
                Ok(follow) => followed.push(follow),
                Err(e) => problems.push(e),
            }
        }
        if !followed.is_empty() {
            self.show_result(&json!(followed), |_| {
                followed.iter().map(follow_text).collect::<Vec<_>>().join("\n")
            })?;
        }
        if !unclear.is_empty() {
            let choices: Vec<String> =
                unclear.iter().map(|c| format!("  {}", source_note(c))).collect();
            problems.push(format!(
                "無法確定是哪一個，請加上 --pick 來源:編號 再執行一次：\n{}",
                choices.join("\n")
            ));
        } else if chosen.is_empty() {
            problems.push(format!("找不到「{}」", pick.as_deref().unwrap_or(name)));
        }
        if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
    }

    fn unfollow(&mut self, args: Vec<String>) -> Result<(), String> {
        let id: i64 = number(&single(args, "追蹤編號")?)?;
        if !self.db()?.remove_follow(id).map_err(db_error)? {
            return Err(format!("找不到追蹤 #{id}"));
        }
        self.show_result(&json!({ "removed": id }), |_| "已取消追蹤".into())
    }

    fn check(&mut self, args: Vec<String>) -> Result<(), String> {
        nothing(args)?;
        let settings = self.settings()?;
        let db = Arc::new(Mutex::new(self.db()?));
        let (probe, get) = probes()?;
        let result = runtime()?.block_on(follows::check_follows(&db, &settings, &probe, &get))?;
        self.show_result(&json!(result), |_| {
            format!("檢查了 {} 個追蹤對象，新增 {} 部新作", result.checked, result.added)
        })?;
        match result.failed {
            0 => Ok(()),
            n => Err(format!("{n} 個檢查失敗，原因請看 idam follows")),
        }
    }

    fn releases(&mut self, args: Vec<String>, status: ReleaseStatus) -> Result<(), String> {
        nothing(args)?;
        let rules = self.settings()?.number_rules;
        let releases = self.db()?.list_releases(status, &rules).map_err(db_error)?;
        self.show_result(&json!(releases), |_| {
            let rows: Vec<String> = releases.iter().map(release_text).collect();
            if rows.is_empty() { "清單是空的".into() } else { rows.join("\n") }
        })
    }

    fn want(&mut self, mut args: Vec<String>) -> Result<(), String> {
        if let Some(id) = take_value(&mut args, "--id")? {
            nothing(args)?;
            return self.mark(number(&id)?, ReleaseStatus::Wanted, "已加入想要清單");
        }
        if args.is_empty() {
            return self.releases(args, ReleaseStatus::Wanted);
        }
        let text = single(args, "番號")?;
        let number = self.db()?.add_wanted_number(&text, &self.settings()?.number_rules)?;
        self.show_result(&json!({ "number": number }), |_| format!("已加入想要清單：{number}"))
    }

    fn ignore(&mut self, args: Vec<String>) -> Result<(), String> {
        let id = number(&single(args, "作品編號")?)?;
        self.mark(id, ReleaseStatus::Ignored, "已移除")
    }

    fn mark(&mut self, id: i64, status: ReleaseStatus, done: &str) -> Result<(), String> {
        let rules = self.settings()?.number_rules;
        let changed = self.db()?.set_release_status(&[id], status, &rules).map_err(db_error)?;
        if changed == 0 {
            return Err(format!("找不到作品 #{id}"));
        }
        self.show_result(&json!({ "changed": changed }), |_| done.into())
    }

    fn organize(&mut self, args: Vec<String>, ask: Ask) -> Result<(), String> {
        match args.first().map(String::as_str) {
            Some("apply") => self.organize_apply(numbers(args[1..].to_vec())?, ask),
            Some("undo") => {
                nothing(args[1..].to_vec())?;
                self.organize_undo(ask)
            }
            _ => {
                let ids = numbers(args)?;
                let db = Arc::new(Mutex::new(self.db()?));
                self.organize_plan(&db, &self.settings()?, ids).map(|_| ())
            }
        }
    }

    /// Prints what would move and returns it
    fn organize_plan(
        &mut self,
        db: &Arc<Mutex<Database>>,
        settings: &AppSettings,
        ids: Vec<i64>,
    ) -> Result<Vec<OrganizeExecutePlanItem>, String> {
        let preview = batch_organize::preview_batch_organize(db, settings, Some(ids))
            .map_err(|e| format!("{e:#}"))?;
        self.show_result(&json!(preview), |_| {
            let (moves, others): (Vec<_>, Vec<_>) =
                preview.items.iter().partition(|item| item.outcome == "move");
            let (in_place, blocked): (Vec<_>, Vec<_>) =
                others.into_iter().partition(|item| item.outcome == "noop");
            let mut text = format!("會搬移 {} 部", moves.len());
            for item in moves {
                text += &format!("\n  #{} {}\n     → {}", item.file_id, item.src_path, item.dst_path);
            }
            text += &format!("\n已在正確位置 {} 部\n不搬移 {} 部", in_place.len(), blocked.len());
            for item in blocked {
                text += &format!("\n{}", outcome_text(item));
            }
            text
        })?;
        Ok(preview
            .items
            .into_iter()
            .filter(|item| item.outcome == "move")
            .map(|item| OrganizeExecutePlanItem { file_id: item.file_id, dst_path: item.dst_path })
            .collect())
    }

    /// The lock to hold while files move
    fn take_library(&self) -> Result<(File, Arc<Mutex<Database>>), String> {
        let db = self.db()?;
        let lock = lock_library(&self.data_dir)
            .map_err(|e| format!("無法確認應用程式是否已關閉: {e}"))?
            .ok_or("應用程式正在執行，請先關閉再搬移檔案，或直接在應用程式內整理")?;
        let pending = db.list_pending_moves().map_err(db_error)?;
        if !pending.is_empty() {
            let mut text = "上次的搬移中斷了，請先開啟一次應用程式讓它完成。\n\
                 還是一樣的話，請接回目的地的磁碟，或在應用程式內對影片按「跳過」並確認："
                .to_string();
            for row in &pending {
                text += &format!("\n  {}\n     → {}", row.path, row.pending_move_to);
            }
            return Err(text);
        }
        Ok((lock, Arc::new(Mutex::new(db))))
    }

    /// Typing the number shows that the list was read
    fn confirm(&mut self, count: usize, action: &str, ask: Ask) -> Result<(), String> {
        let question = format!("要{action} {count} 部影片的檔案，請輸入 {count} 確認：");
        let _ = self.out.flush();
        if ask(&question)?.trim() == count.to_string() {
            Ok(())
        } else {
            Err("已取消，沒有搬移任何檔案".into())
        }
    }

    fn organize_apply(&mut self, ids: Vec<i64>, ask: Ask) -> Result<(), String> {
        let settings = self.settings()?;
        let (_lock, db) = self.take_library()?;
        let plans = self.organize_plan(&db, &settings, ids)?;
        if plans.is_empty() {
            return Ok(());
        }
        self.confirm(plans.len(), "搬移", ask)?;
        let result = batch_organize::execute_batch_organize(&db, &settings, plans, None)
            .map_err(|e| format!("{e:#}"))?;
        self.show_result(&json!(result), |_| {
            format!("已搬移 {} 部；要還原請執行 idam organize undo", result.moved)
        })?;
        finish(result.items.iter().filter(|i| i.status != "moved").map(|i| (&i.src_path, &i.error)))
    }

    fn organize_undo(&mut self, ask: Ask) -> Result<(), String> {
        let (_lock, db) = self.take_library()?;
        let (batch_id, batch) = {
            let db = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
            let batch = db.latest_undoable_organize_batch().map_err(db_error)?;
            let batch = batch.ok_or("沒有可以還原的整理")?;
            let mut items = db.list_organize_batch_items(batch.id).map_err(db_error)?;
            items.retain(|i| i.status == "moved" || i.status == "undo_refused");
            (batch.id, items)
        };
        self.show_result(&json!(batch), |_| {
            let mut text = format!("會還原 {} 部", batch.len());
            for item in &batch {
                text += &format!("\n  {}\n     → {}", item.dst_path, item.src_path);
            }
            text
        })?;
        self.confirm(batch.len(), "還原", ask)?;
        let result = batch_organize::undo_organize_batch(&db, Some(batch_id), None)
            .map_err(|e| format!("{e:#}"))?;
        self.show_result(&json!(result), |_| format!("已還原 {} 部", result.undone))?;
        let ids: Vec<i64> = batch.iter().map(|i| i.id).collect();
        let left = result.items.iter().filter(|i| ids.contains(&i.id) && i.status != "undone");
        finish(left.map(|i| (&i.dst_path, &i.error)))
    }
}

/// Fails when some files stayed where they were
fn finish<'a>(left: impl Iterator<Item = (&'a String, &'a Option<String>)>) -> Result<(), String> {
    let left: Vec<String> = left
        .map(|(path, error)| format!("  {path}（{}）", error.as_deref().unwrap_or("未搬移")))
        .collect();
    if left.is_empty() {
        return Ok(());
    }
    Err(format!("{} 部沒有完成：\n{}", left.len(), left.join("\n")))
}

fn follow_text(follow: &Follow) -> String {
    let kind = match (follow.source.as_str(), follow.kind) {
        ("feed", _) => "RSS",
        (_, NameKind::Actor) => "演員",
        (_, NameKind::Studio) => "廠商",
    };
    let error = follow.last_error.as_ref().map(|e| format!("檢查失敗：{e}"));
    let source = if kind == "RSS" { follow.remote_id.clone() } else { follow.source.clone() };
    let parts = [follow.name.clone(), kind.into(), source, error.unwrap_or_default()];
    format!("  #{} {}", follow.id, line(&parts))
}

fn release_text(release: &Release) -> String {
    let owned = release.owned_file_id.map(|id| format!("已在片庫 #{id}"));
    let parts = [&release.number, &release.title, &release.studio, &release.release_date, &owned];
    format!("  #{} {}", release.id, line(&parts.map(|p| p.clone().unwrap_or_default())))
}

fn probes() -> Result<(JsonPostProbe, JsonGetProbe), String> {
    Ok((
        crate::scraper::reqwest_json_post_probe(Duration::from_secs(30))?,
        crate::theporndb::reqwest_json_get_probe(Duration::from_secs(20))?,
    ))
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Runtime::new().map_err(|e| format!("無法啟動: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Metadata;
    use crate::settings::settings_filename;

    struct Library {
        dir: tempfile::TempDir,
    }

    impl Library {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            Database::new(dir.path().join("intelligent_dam.db").to_str().unwrap()).unwrap();
            let settings = r#"{"outputTemplate":"sorted/{{title}}.{{ext}}"}"#;
            std::fs::write(dir.path().join(settings_filename), settings).unwrap();
            Library { dir }
        }

        fn db(&self) -> Database {
            Database::open_existing(&self.dir.path().join("intelligent_dam.db")).unwrap()
        }

        fn video(&self, name: &str, title: &str) -> (i64, PathBuf) {
            let path = self.dir.path().join(name);
            std::fs::write(&path, title).unwrap();
            let db = self.db();
            let id = db.insert_file(path.to_str().unwrap(), title.len() as u64, None).unwrap();
            db.update_metadata(&Metadata {
                file_id: id,
                title: Some(title.into()),
                studio: Some("S1".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: Some("test".into()),
            })
            .unwrap();
            (id, path)
        }

        /// What was printed, and how it ended when the person types `answer`
        fn answer(&self, command: &str, answer: &str) -> (String, Result<(), String>) {
            let mut args: Vec<String> = command.split_whitespace().map(String::from).collect();
            args.extend(["--data-dir".into(), self.dir.path().to_str().unwrap().into()]);
            let mut out = Vec::new();
            let result = run(args, &mut out, &mut |_| Ok(format!("{answer}\n")));
            (String::from_utf8(out).unwrap(), result)
        }

        fn ok(&self, command: &str) -> String {
            let (text, result) = self.answer(command, "");
            result.unwrap_or_else(|e| panic!("{command}: {e}"));
            text
        }

        fn fails(&self, command: &str) -> String {
            self.answer(command, "").1.expect_err(command)
        }
    }

    #[test]
    fn finds_and_shows_videos_as_text_or_json() {
        let library = Library::new();
        let (a, path) = library.video("a.mp4", "Alpha");
        library.video("b.mp4", "Beta");
        library.db().set_file_rating(a, Some(5)).unwrap();
        assert!(library.ok("search").contains("共 2 部"));
        let found = library.ok("search Alph --min-rating 4 --unplayed");
        assert!(found.contains("共 1 部") && found.contains("Alpha｜S1｜a.mp4"), "{found}");
        let found: Value = serde_json::from_str(&library.ok("search --unrated --json")).unwrap();
        assert_eq!((&found["total"], &found["videos"][0]["title"]), (&json!(1), &json!("Beta")));
        let shown = library.ok(&format!("show {a}"));
        assert!(shown.contains(path.to_str().unwrap()) && shown.contains("評分：5"), "{shown}");
        assert!(library.ok("health").contains("缺封面：2"));
        assert!(library.ok("help").contains("idam organize apply"));
        // A mistake never runs as something else
        for wrong in ["search --ratting 4", "search --tag", "search --tag 沒有", "show x", "show 99",
            "health now", "delete 1", "organize aply", "organize undo 3"]
        {
            library.fails(wrong);
        }
    }

    #[test]
    fn tags_all_given_videos_or_none_and_can_be_undone() {
        let library = Library::new();
        let (a, _) = library.video("a.mp4", "Alpha");
        let (b, _) = library.video("b.mp4", "Beta");
        assert!(library.fails(&format!("tag 海邊 {a} 99")).contains("#99"));
        assert!(library.db().get_file_tags(a).unwrap().is_empty());
        assert!(library.ok(&format!("tag 海邊 {a} {b}")).contains("2 部"));
        assert!(library.ok("search --tag 海邊").contains("共 2 部"));
        assert!(library.ok(&format!("tag 海邊 {a}")).contains("0 部"));
        let logged: i64 = library
            .db()
            .conn
            .query_row("SELECT COUNT(*) FROM MetadataChangeItems", [], |row| row.get(0))
            .unwrap();
        assert_eq!(logged, 2, "the app can take each change back");
    }

    #[test]
    fn keeps_the_want_list() {
        let library = Library::new();
        assert!(library.ok("want abc-123").contains("ABC-123"));
        let listed: Value = serde_json::from_str(&library.ok("want --json")).unwrap();
        let id = &listed[0]["id"];
        assert!(library.ok("want").contains("ABC-123"));
        library.ok(&format!("ignore {id}"));
        assert!(library.ok("want").contains("空的"));
        assert!(library.fails("want --id 99").contains("#99"));
        assert!(library.ok("new").contains("空的"));
    }

    #[test]
    fn follows_only_what_is_certain() {
        let library = Library::new();
        assert!(library.fails("follow actor Ada").contains("API key"), "nothing is set up");
        assert!(library.fails("follow person Ada").contains("用法"));
        let mut settings = AppSettings::default();
        settings.stashdb_source.enabled = true;
        settings.stashdb_api_key = "k".into();
        settings.stashdb_source.request_interval_ms = 0;
        let db = Arc::new(Mutex::new(library.db()));
        let follow = |names: &[(&str, &str)], pick: Option<&str>| {
            let found: Vec<Value> =
                names.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect();
            let probe: JsonPostProbe = Box::new(move |_, _, body| {
                let data = if body.contains("queryScenes") {
                    json!({ "queryScenes": { "scenes": [] } })
                } else {
                    json!({ "found": found })
                };
                Box::pin(async move { Ok((200, json!({ "data": data }).to_string())) })
            });
            let get: JsonGetProbe = Box::new(|_, _| Box::pin(async { Err("off".into()) }));
            let mut out = Vec::new();
            let mut cli =
                Cli { data_dir: library.dir.path().into(), json: false, out: &mut out };
            let pick = pick.map(String::from);
            runtime().unwrap().block_on(cli.follow_name(
                &db, NameKind::Actor, "ada", pick, &settings, &probe, &get,
            ))
        };
        let count = || db.lock().unwrap().list_follows().unwrap().len();
        let twins = [("1", "Ada"), ("2", "Ada")];
        let error = follow(&twins, None).unwrap_err();
        assert!(error.contains("stashdb:1") && error.contains("stashdb:2"), "{error}");
        assert!(follow(&[("1", "Adam")], None).is_err());
        assert!(follow(&twins, Some("stashdb:3")).is_err());
        assert_eq!(count(), 0);
        follow(&twins, Some("stashdb:2")).unwrap();
        assert_eq!(count(), 1);
        follow(&[("7", "Ada")], None).unwrap();
        assert_eq!(count(), 2);
        let listed = library.ok("follows");
        assert!(listed.contains("ada｜演員｜stashdb"), "{listed}");
        library.ok("unfollow 1");
        assert!(library.fails("unfollow 1").contains("#1"));
    }

    #[test]
    fn moves_files_only_after_the_count_is_typed_and_takes_them_back() {
        let library = Library::new();
        let (a, path) = library.video("a.mp4", "Alpha");
        library.video("b.mp4", "Beta");
        let moved = library.dir.path().join("sorted").join("Alpha.mp4");
        assert!(library.ok("organize").contains("會搬移 2 部"));
        let apply = format!("organize apply {a}");
        for wrong in ["", "y", "2"] {
            let (text, result) = library.answer(&apply, wrong);
            assert!(text.contains("會搬移 1 部"), "{text}");
            assert!(result.unwrap_err().contains("取消"));
        }
        assert!(path.is_file() && !moved.exists());
        let (_, result) = library.answer(&apply, "1");
        result.unwrap();
        assert!(!path.exists() && moved.is_file());

        assert!(library.answer("organize undo", "no").1.is_err());
        assert!(moved.is_file());
        let (text, result) = library.answer("organize undo", "1");
        result.unwrap();
        assert!(text.contains("已還原 1 部"), "{text}");
        assert!(path.is_file() && !moved.exists());
        assert!(library.fails("organize undo").contains("沒有可以還原"));
    }

    #[test]
    fn a_file_that_could_not_be_moved_is_reported() {
        let library = Library::new();
        library.video("a.mp4", "Alpha");
        library.answer("organize apply", "1").1.unwrap();
        std::fs::remove_file(library.dir.path().join("sorted").join("Alpha.mp4")).unwrap();
        let (_, result) = library.answer("organize undo", "1");
        assert!(result.unwrap_err().contains("Alpha.mp4"));
    }

    #[test]
    fn never_moves_while_the_app_runs_or_after_an_unfinished_move() {
        let library = Library::new();
        let (a, path) = library.video("a.mp4", "Alpha");
        let app = lock_library(library.dir.path()).unwrap().expect("free");
        assert!(lock_library(library.dir.path()).unwrap().is_none());
        for command in ["organize apply", "organize undo"] {
            assert!(library.answer(command, "1").1.unwrap_err().contains("正在執行"));
        }
        assert!(library.ok("organize").contains("會搬移 1 部"), "looking is fine");
        drop(app);

        let update = "UPDATE Files SET pending_move_to = '/x.mp4' WHERE id = ?1";
        library.db().conn.execute(update, [a]).unwrap();
        let refused = library.answer("organize apply", "1").1.unwrap_err();
        for part in ["中斷", "跳過", "a.mp4", "x.mp4"] {
            assert!(refused.contains(part), "{refused}");
        }
        library.db().conn.execute("UPDATE Files SET pending_move_to = NULL", []).unwrap();

        // Broken settings must not fall back to the default folder rules
        std::fs::write(library.dir.path().join(settings_filename), "{").unwrap();
        assert!(library.answer("organize apply", "1").1.unwrap_err().contains("設定檔"));
        assert!(path.is_file());
        let files = || std::fs::read_dir(library.dir.path()).unwrap().count();
        let before = files();
        assert!(!library.dir.path().join("settings.json.unreadable").exists(), "only looks");

        // The app has seen it broken, then the file was deleted: no new installation
        SettingsStore::new(library.dir.path()).load().unwrap_err();
        std::fs::remove_file(library.dir.path().join(settings_filename)).unwrap();
        for command in ["organize", "organize apply"] {
            assert!(library.answer(command, "1").1.unwrap_err().contains("不見了"));
        }
        assert!(path.is_file());
        assert_eq!(files(), before, "the note is still there");
        std::fs::remove_file(library.dir.path().join("settings.json.unreadable")).unwrap();
        assert!(library.ok("organize").contains("會搬移 1 部"), "defaults");
    }
}
