//! Tauri commands for smart lists and other library tools

use crate::database::{Database, LibraryQuery};
use crate::ai_access::AiTagBatch;
use crate::commands::{enqueue_pipeline_jobs, get_settings};
use crate::duplicate_reclaim::{check_disk, move_to_trash, DiskState, DuplicateReport};
use crate::follows::{
    self, Follow, FollowCandidate, FollowCheck, FollowSearch, Release, ReleaseStatus,
};
use crate::file_open::resolve_existing_library_path;
use crate::library_health::HealthReport;
use crate::name_aliases::{NameKind, NameMerge, NameMergeUndo};
use crate::smart_lists::{SmartList, ORIGIN_USER};
use crate::pipeline::PipelineOptions;
use crate::play_wall::WallItem;
use crate::settings::SettingsStore;
use crate::task_queue::TaskQueue;
use crate::subtitlecat::{self, OnlineSubtitle};
use crate::subtitles::{self, Subtitle};
use crate::taste::TasteProfile;
use crate::ManagedDatabase;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// Run DB work off the UI thread while holding the shared connection
async fn with_db<T, F>(db: State<'_, ManagedDatabase>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Database) -> Result<T, String> + Send + 'static,
{
    let db = ManagedDatabase::clone(&db);
    tokio::task::spawn_blocking(move || {
        let guard = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
        work(&guard)
    })
    .await
    .map_err(|e| format!("library task join error: {e}"))?
}

#[tauri::command]
pub async fn list_smart_lists_command(
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<SmartList>, String> {
    with_db(db, |db| {
        db.list_smart_lists().map_err(|e| format!("讀取片單失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn create_smart_list_command(
    name: String,
    query: LibraryQuery,
    db: State<'_, ManagedDatabase>,
) -> Result<SmartList, String> {
    with_db(db, move |db| db.create_smart_list(&name, &query, ORIGIN_USER)).await
}

#[tauri::command]
pub async fn update_smart_list_command(
    id: i64,
    name: Option<String>,
    query: Option<LibraryQuery>,
    db: State<'_, ManagedDatabase>,
) -> Result<SmartList, String> {
    with_db(db, move |db| {
        db.update_smart_list(id, name.as_deref(), query.as_ref())
    })
    .await
}

#[tauri::command]
pub async fn delete_smart_list_command(
    id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<bool, String> {
    with_db(db, move |db| {
        db.delete_smart_list(id).map_err(|e| format!("刪除片單失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn preview_name_merge_command(
    kind: NameKind,
    names: Vec<String>,
    canonical: String,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMerge, String> {
    with_db(db, move |db| db.preview_name_merge(kind, &names, &canonical)).await
}

#[tauri::command]
pub async fn merge_names_command(
    kind: NameKind,
    names: Vec<String>,
    canonical: String,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMerge, String> {
    with_db(db, move |db| db.merge_names(kind, &names, &canonical)).await
}

#[tauri::command]
pub async fn last_name_merge_command(
    kind: NameKind,
    db: State<'_, ManagedDatabase>,
) -> Result<Option<NameMerge>, String> {
    with_db(db, move |db| {
        db.last_name_merge(kind)
            .map_err(|e| format!("讀取合併紀錄失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn undo_name_merge_command(
    kind: NameKind,
    id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<NameMergeUndo, String> {
    with_db(db, move |db| db.undo_name_merge(kind, id)).await
}

#[tauri::command]
pub async fn duplicate_report_command(
    db: State<'_, ManagedDatabase>,
) -> Result<DuplicateReport, String> {
    let mut report = with_db(db, |db| {
        db.duplicate_report()
            .map_err(|e| format!("讀取重複檔失敗: {e}"))
    })
    .await?;
    tokio::task::spawn_blocking(move || {
        check_disk(&mut report);
        report
    })
    .await
    .map_err(|e| format!("library task join error: {e}"))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn reclaim_duplicate_command(
    keep_id: i64,
    keep_seen: DiskState,
    remove_id: i64,
    remove_seen: DiskState,
    db: State<'_, ManagedDatabase>,
    queue: State<'_, Arc<TaskQueue>>,
    settings_store: State<'_, Mutex<SettingsStore>>,
    app: AppHandle,
) -> Result<(), String> {
    for id in [keep_id, remove_id] {
        if queue.has_active_pipeline(id)? {
            return Err("檔案正在背景處理中，請稍後再試".into());
        }
    }
    let shared = ManagedDatabase::clone(&db);
    let was_suspect = with_db(db, move |db| {
        let suspect = db
            .get_pending_suspected_duplicate(keep_id)
            .map_err(|e| format!("讀取重複檔失敗: {e}"))?
            .is_some_and(|row| row.keeper_id == remove_id);
        db.reclaim_duplicate(keep_id, keep_seen, remove_id, remove_seen, move_to_trash)?;
        Ok(suspect)
    })
    .await?;
    // Suspects skip the pipeline until resolved, same as "ignore" on the card
    let options = PipelineOptions::from_env();
    if was_suspect && !options.is_noop() {
        // Without settings the file stays where it is, not where default rules put it
        if let Err(e) = get_settings(&settings_store).and_then(|settings| {
            enqueue_pipeline_jobs(Some(&app), &shared, &queue, &settings, vec![keep_id], options)
        }) {
            eprintln!("reclaim_duplicate: enqueue pipeline failed for {keep_id}: {e}");
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn reclaim_leftover_command(
    tombstone_id: i64,
    seen: DiskState,
    db: State<'_, ManagedDatabase>,
) -> Result<(), String> {
    with_db(db, move |db| db.reclaim_leftover(tombstone_id, seen, move_to_trash)).await
}

#[tauri::command]
pub async fn health_report_command(
    db: State<'_, ManagedDatabase>,
) -> Result<HealthReport, String> {
    with_db(db, |db| {
        db.health_report()
            .map_err(|e| format!("讀取健康報告失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn taste_profile_command(
    db: State<'_, ManagedDatabase>,
) -> Result<TasteProfile, String> {
    with_db(db, |db| {
        db.taste_profile()
            .map_err(|e| format!("分析口味失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn play_wall_command(
    query: LibraryQuery,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<WallItem>, String> {
    let rules = get_settings(&settings_store)?.number_rules;
    with_db(db, move |db| {
        db.play_wall(&query, &rules)
            .map_err(|e| format!("讀取播放牆失敗: {e}"))
    })
    .await
}

/// Let the page read this one library video and return its path.
/// The asset scope stays closed for every other file on disk.
#[tauri::command]
pub async fn prepare_playback_command(
    file_id: i64,
    app: AppHandle,
    db: State<'_, ManagedDatabase>,
) -> Result<String, String> {
    let path = beside_video(db, file_id, |video| Ok(video.to_path_buf())).await?;
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| format!("無法讀取影片: {e}"))?;
    Ok(path.to_string_lossy().into_owned())
}

/// Count a play that happened inside the app
#[tauri::command]
pub async fn record_play_command(
    file_id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<(), String> {
    with_db(db, move |db| {
        db.record_file_play(file_id)
            .map_err(|e| format!("更新播放紀錄失敗：{e}"))
    })
    .await
}

/// Read files next to a library video without holding the database
async fn beside_video<T, F>(
    db: State<'_, ManagedDatabase>,
    file_id: i64,
    work: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&std::path::Path) -> Result<T, String> + Send + 'static,
{
    let db = ManagedDatabase::clone(&db);
    tokio::task::spawn_blocking(move || work(&resolve_existing_library_path(&db, file_id)?))
        .await
        .map_err(|e| format!("subtitle task join error: {e}"))?
}

#[tauri::command]
pub async fn list_subtitles_command(
    file_id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<String>, String> {
    beside_video(db, file_id, |video| {
        let found = subtitles::subtitles_beside(video)?;
        Ok(found.iter().map(|path| subtitles::file_name(path)).collect())
    })
    .await
}

#[tauri::command]
pub async fn load_subtitle_command(
    file_id: i64,
    name: String,
    db: State<'_, ManagedDatabase>,
) -> Result<Subtitle, String> {
    beside_video(db, file_id, move |video| {
        subtitles::load_beside(video, &name)
    })
    .await
}

/// The file dialog runs here, so the page never sends a path to read
#[tauri::command]
pub async fn choose_subtitle_command(
    file_id: i64,
    window: tauri::WebviewWindow,
    db: State<'_, ManagedDatabase>,
) -> Result<Option<Subtitle>, String> {
    beside_video(db, file_id, move |video| {
        let mut dialog = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("選擇字幕檔")
            .add_filter("字幕", &subtitles::subtitle_extensions);
        if let Some(folder) = video.parent() {
            dialog = dialog.set_directory(folder);
        }
        let Some(picked) = dialog.blocking_pick_file() else {
            return Ok(None);
        };
        let path = picked
            .into_path()
            .map_err(|e| format!("無法讀取字幕檔：{e}"))?;
        subtitles::load_file(&path).map(Some)
    })
    .await
}

fn web_get() -> Result<crate::theporndb::JsonGetProbe, String> {
    crate::theporndb::reqwest_json_get_probe(std::time::Duration::from_secs(20))
}

#[tauri::command]
pub async fn find_online_subtitles_command(
    file_id: i64,
    db: State<'_, ManagedDatabase>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<Vec<OnlineSubtitle>, String> {
    let settings = get_settings(&settings_store)?;
    let video = beside_video(db, file_id, |video| Ok(video.to_path_buf())).await?;
    subtitlecat::search(&video, &settings, &web_get()?).await
}

/// Saves the file next to the video and returns its name
#[tauri::command]
pub async fn download_online_subtitle_command(
    file_id: i64,
    page: String,
    db: State<'_, ManagedDatabase>,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<String, String> {
    let settings = get_settings(&settings_store)?;
    let (language, text) = subtitlecat::download(&page, &settings, &web_get()?).await?;
    beside_video(db, file_id, move |video| {
        subtitles::save_beside(video, language, &text)
    })
    .await
}

/// Lets the library page notice writes made through the AI interface
#[tauri::command]
pub async fn library_data_version_command(
    db: State<'_, ManagedDatabase>,
) -> Result<i64, String> {
    with_db(db, |db| {
        db.data_version()
            .map(crate::db_backup::data_version_across_restores)
            .map_err(|e| format!("讀取資料版本失敗: {e}"))
    })
    .await
}

/// How an AI assistant starts the interface
#[derive(serde::Serialize)]
pub struct AiConnection {
    command: String,
    args: Vec<String>,
}

#[tauri::command]
pub fn ai_connection_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<AiConnection, String> {
    let program = std::env::current_exe().map_err(|e| format!("找不到程式位置: {e}"))?;
    let store = settings_store
        .lock()
        .map_err(|e| format!("Settings lock error: {e}"))?;
    Ok(AiConnection {
        command: program.to_string_lossy().into_owned(),
        args: vec![
            "--mcp".into(),
            store.app_data_dir().to_string_lossy().into_owned(),
        ],
    })
}

#[tauri::command]
pub async fn list_ai_tag_batches_command(
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<AiTagBatch>, String> {
    with_db(db, |db| {
        db.list_ai_tag_batches()
            .map_err(|e| format!("讀取 AI 標籤紀錄失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn undo_ai_tag_batch_command(
    batch_id: i64,
    db: State<'_, ManagedDatabase>,
) -> Result<usize, String> {
    with_db(db, move |db| db.undo_ai_tag_batch(batch_id)).await
}

fn follow_probe() -> Result<crate::scraper::JsonPostProbe, String> {
    crate::scraper::reqwest_json_post_probe(std::time::Duration::from_secs(30))
}

#[tauri::command]
pub async fn list_follows_command(db: State<'_, ManagedDatabase>) -> Result<Vec<Follow>, String> {
    with_db(db, |db| {
        db.list_follows().map_err(|e| format!("讀取追蹤清單失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn search_follow_candidates_command(
    kind: NameKind,
    name: String,
    settings_store: State<'_, Mutex<SettingsStore>>,
) -> Result<FollowSearch, String> {
    let settings = get_settings(&settings_store)?;
    follows::search_candidates(kind, &name, &settings, &follow_probe()?, &web_get()?).await
}

#[tauri::command]
pub async fn follow_command(
    kind: NameKind,
    name: String,
    candidate: FollowCandidate,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<Follow, String> {
    let settings = get_settings(&settings_store)?;
    let (probe, get) = (follow_probe()?, web_get()?);
    follows::follow_candidate(&db, kind, &name, &candidate, &settings, &probe, &get).await
}

#[tauri::command]
pub async fn unfollow_command(id: i64, db: State<'_, ManagedDatabase>) -> Result<bool, String> {
    with_db(db, move |db| {
        db.remove_follow(id).map_err(|e| format!("取消追蹤失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn check_follows_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<FollowCheck, String> {
    let settings = get_settings(&settings_store)?;
    follows::check_follows(&db, &settings, &follow_probe()?, &web_get()?).await
}

/// Follow a public RSS or Atom address (#85)
#[tauri::command]
pub async fn follow_feed_command(
    url: String,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<Follow, String> {
    let settings = get_settings(&settings_store)?;
    follows::follow_feed(&db, &url, &settings, &web_get()?).await
}

#[tauri::command]
pub async fn list_releases_command(
    status: ReleaseStatus,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<Vec<Release>, String> {
    let rules = get_settings(&settings_store)?.number_rules;
    with_db(db, move |db| {
        db.list_releases(status, &rules)
            .map_err(|e| format!("讀取新作失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn count_new_releases_command(
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<usize, String> {
    let rules = get_settings(&settings_store)?.number_rules;
    with_db(db, move |db| {
        db.count_new_releases(&rules)
            .map_err(|e| format!("讀取新作數量失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn set_release_status_command(
    ids: Vec<i64>,
    status: ReleaseStatus,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<usize, String> {
    let rules = get_settings(&settings_store)?.number_rules;
    with_db(db, move |db| {
        db.set_release_status(&ids, status, &rules)
            .map_err(|e| format!("更新新作失敗: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn add_wanted_number_command(
    number: String,
    settings_store: State<'_, Mutex<SettingsStore>>,
    db: State<'_, ManagedDatabase>,
) -> Result<String, String> {
    let rules = get_settings(&settings_store)?.number_rules;
    with_db(db, move |db| db.add_wanted_number(&number, &rules)).await
}
