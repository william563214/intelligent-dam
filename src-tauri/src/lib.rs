// Pre-existing test style uses Default then field assign clippy all-targets
#![cfg_attr(test, allow(clippy::field_reassign_with_default))]

mod app_log;
mod database;
mod batch_organize;
mod browser_links;
mod cli;
mod connectivity;
mod db_backup;
mod disk_space;
mod error_report;
mod file_open;
mod missing_reconcile;
mod moving;
mod file_stability;
mod file_status;
mod folder_tags;
mod folder_tree;
mod metadata_merge;
mod scanner;
mod ffmpeg;
mod path_suppression;
mod path_template;
mod smart_lists;
mod studio_fold;
mod phash;
mod ai_access;
mod mcp_server;
mod name_aliases;
mod number_rules;
mod feeds;
mod follows;
mod subtitlecat;
mod subtitles;
mod taste;
mod play_wall;
mod duplicate_reclaim;
mod library_health;
mod pipeline;
mod scraper;
mod theporndb;
mod settings;
mod task_queue;
mod watcher;
mod commands;
mod library_commands;

/// Minimal re-exports for `tests/` command-layer integration tests.
#[cfg(feature = "test-support")]
pub mod test_support;

use database::Database;
use settings::SettingsStore;
use std::path::Path;
use std::sync::{Arc, Mutex};
use task_queue::TaskQueue;
use tauri::{Emitter, Manager};
use tauri_plugin_deep_link::DeepLinkExt;
use watcher::WatcherManager;

/// Managed DB type (`app.manage(db)`). Command params must use `State<'_, ManagedDatabase>`.
pub(crate) type ManagedDatabase = Arc<Mutex<Database>>;
/// Managed settings type (`app.manage(Mutex::new(settings_store))`).
/// Command params must use `State<'_, ManagedSettingsStore>` — NOT `Arc<Mutex<...>>`.
/// A wrong Arc wrapper still compiles (both expose `.lock()`), but Tauri resolves
/// state by exact TypeId and returns state-not-managed at runtime.
pub(crate) type ManagedSettingsStore = Mutex<SettingsStore>;
/// Managed task queue type (`app.manage(queue)`).
pub(crate) type ManagedTaskQueue = Arc<TaskQueue>;

// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/

#[allow(non_upper_case_globals)]
const database_error_dialog_title: &str = "Intelligent DAM — 資料庫錯誤";

/// 組裝資料庫初始化失敗的使用者訊息 供對話框與日誌共用
pub(crate) fn format_database_init_error(db_path: &Path, err: &impl std::fmt::Display) -> String {
    format!(
        "無法初始化資料庫 應用程式即將結束\n\n路徑: {}\n錯誤: {}\n\n若持續失敗 請備份後刪除損壞的資料庫檔再重試",
        db_path.display(),
        err
    )
}

/// 同步顯示錯誤對話框 必須可在 Tauri setup 主執行緒呼叫
///
/// Linux 絕不使用 rfd gtk3 `show()`：其 `GtkGlobalThread::run_blocking` 會在
/// tao `run_return` / `with_thread_default` 持有的 default MainContext 內靜默死鎖
/// Linux 順序：zenity → kdialog → 僅 stderr（呼叫端已 eprintln）後由呼叫端 exit(1)
/// Windows / macOS 使用 rfd 原生對話框（cfg 與 Cargo.toml target 一致 避免 BSD 編譯失敗）
fn show_blocking_error_dialog(title: &str, message: &str) {
    // 測試專用：略過任何對話框 UI 讓呼叫端直接 exit(1)
    // 正式發行路徑請勿設定 IDAM_SKIP_ERROR_DIALOG
    if std::env::var_os("IDAM_SKIP_ERROR_DIALOG").is_some() {
        return;
    }

    #[cfg(target_os = "linux")]
    {
        // 若 zenity 已成功啟動但 display 失敗 仍視為已嘗試顯示（有 exit code 即返回）
        if let Ok(status) = std::process::Command::new("zenity")
            .arg("--error")
            .arg(format!("--title={title}"))
            .arg(format!("--text={message}"))
            .arg("--no-markup")
            .arg("--width=520")
            .status()
        {
            if status.code().is_some() {
                return;
            }
        }
        if let Ok(status) = std::process::Command::new("kdialog")
            .arg(format!("--title={title}"))
            .arg("--error")
            .arg(message)
            .status()
        {
            // 有 exit code 即視為已嘗試顯示 區塊結束後函式返回
            let _ = status.code();
        }
        // 無 zenity / kdialog：不呼叫 rfd 僅依賴呼叫端 stderr
    }

    // Omit rfd under cfg(test) so `cargo test --lib` harnesses do not import
    // TaskDialogIndirect (comctl32 v6). Release builds and `tests/*` binaries
    // still link rfd; the latter get Common-Controls via rustc-link-arg-tests.
    #[cfg(all(any(windows, target_os = "macos"), not(test)))]
    {
        let _ = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(title)
            .set_description(message)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

/// 顯示錯誤後以 exit(1) 結束 不回傳 Err 以免 Failed to setup app panic
fn show_database_init_error_and_exit(db_path: &Path, err: &impl std::fmt::Display) -> ! {
    let message = format_database_init_error(db_path, err);
    eprintln!("error: {message}");
    show_blocking_error_dialog(database_error_dialog_title, &message);
    std::process::exit(1);
}

/// Serve AI assistants over stdio instead of opening the window
pub fn run_mcp(data_dir: std::path::PathBuf) -> std::io::Result<()> {
    mcp_server::run(data_dir)
}

/// The `idam` command line tool; returns its exit code
pub fn run_cli(args: Vec<String>) -> i32 {
    cli::main(args)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be the first plugin: a second start ends here, before it opens the database
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // A link (#86) is handled quietly; starting the program again shows it
            if args.len() > 1 {
                return;
            }
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // 初始化資料庫與設定儲存（同屬 app data dir）
            let app_data_dir = app.path().app_data_dir().unwrap();
            std::fs::create_dir_all(&app_data_dir).unwrap();
            let db_path = app_data_dir.join("intelligent_dam.db");

            // #87: startup recovery must not touch files `idam organize` is still moving
            match cli::lock_library(&app_data_dir) {
                Ok(Some(lock)) => {
                    app.manage(lock);
                }
                Ok(None) => {
                    let message = "命令列工具 idam 正在搬移檔案，請等它完成後再開啟應用程式";
                    eprintln!("error: {message}");
                    show_blocking_error_dialog("Intelligent DAM", message);
                    std::process::exit(1);
                }
                Err(e) => eprintln!("warn: could not lock the library for idam: {e}"),
            }

            let settings_store = SettingsStore::new(&app_data_dir);
            let upgrade_copy = db_backup::backup_before_upgrade(
                &db_path,
                &app_data_dir,
                &settings_store.load().unwrap_or_default().backup_dir,
            );
            let db = match Database::new(db_path.to_str().unwrap()) {
                Ok(db) => db,
                Err(e) => {
                    let mut message = e.to_string();
                    if let Ok(Some(copy)) = &upgrade_copy {
                        message += &format!("\n\n升級前的資料庫副本：{}", copy.display());
                    }
                    show_database_init_error_and_exit(&db_path, &message);
                }
            };
            // #98: configure stderr / optional file logger before other startup work
            {
                let boot_settings = settings_store.load().unwrap_or_default();
                app_log::configure(&app_data_dir, &boot_settings);
                error_report::report_panics();
                app_log::info("intelligent-dam starting");
            }

            match upgrade_copy {
                Ok(Some(copy)) => app_log::info(&format!(
                    "library copied before its upgrade: {}",
                    copy.display()
                )),
                Ok(None) => {}
                Err(e) => {
                    app_log::warn(&format!("library not copied before its upgrade: {e:#}"));
                    let _ = db.insert_error_log(
                        "backup",
                        None,
                        None,
                        "database backup before upgrade failed",
                        Some(&format!("{e:#}")),
                    );
                }
            }

            // Arc so Watcher ingest worker can share the same mutex
            let db = Arc::new(Mutex::new(db));

            // #80: a hand-edited broken rule is skipped, so tell the user why
            if let Some(message) = settings_store
                .load()
                .ok()
                .and_then(|s| number_rules::first_rule_error(&s.number_rules))
            {
                commands::persist_settings_warning(&db, &message);
            }

            // #66: finish durable pending_move_to intents left by a mid-move crash
            match pipeline::recover_pending_moves(&db) {
                Ok(n) if n > 0 => {
                    eprintln!("info: recovered {n} pending_move_to row(s) on startup");
                }
                Ok(_) => {}
                Err(e) => {
                    app_log::warn(&format!(
                        "pending_move_to startup recovery failed: {e:#}"
                    ));
                    if let Ok(guard) = db.lock() {
                        if let Err(log_err) = guard.insert_error_log(
                            "move",
                            None,
                            None,
                            &format!("pending_move_to startup recovery failed: {e:#}"),
                            None,
                        ) {
                            app_log::warn(&format!(
                                "ErrorLog after pending recovery failure: {log_err}"
                            ));
                        }
                    }
                }
            }

            // #95: clear processing rows that already have phash after a mid-scan crash
            // (rows still lacking phash stay processing so the next scan re-queues them)
            {
                match db.lock() {
                    Ok(guard) => match scanner::recover_interrupted_phash_processing(&guard) {
                        Ok(n) if n > 0 => {
                            eprintln!(
                                "info: recovered {n} interrupted phash processing row(s) on startup"
                            );
                        }
                        Ok(_) => {}
                        Err(e) => {
                            eprintln!("warn: interrupted phash processing recovery failed: {e:#}");
                            scanner::log_interrupted_phash_recovery_failure(&guard, &e);
                        }
                    },
                    Err(e) => {
                        eprintln!("warn: db lock for phash processing recovery: {e}");
                    }
                }
            }

            // #73: promote batch items left as moving/undoing after pending recovery
            match batch_organize::reconcile_organize_batches_after_recovery(&db) {
                Ok(n) if n > 0 => {
                    eprintln!("info: reconciled {n} organize batch item(s) on startup");
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!("warn: organize batch reconcile failed: {e:#}");
                }
            }

            // #59 S2: scan leftover sidecars off the UI thread (large / network roots)
            // Only `scan_directories` are walked absolute-template output roots are
            // not covered (see PR notes). Dedup ErrorLog by category+path+message.
            {
                let settings = settings_store.load().unwrap_or_default();
                let roots = settings.scan_directories.clone();
                let db_scan = Arc::clone(&db);
                std::thread::spawn(move || {
                    let leftovers = path_template::scan_idam_transient_leftovers(&roots);
                    let Ok(guard) = db_scan.lock() else {
                        eprintln!("warn: startup sidecar scan could not lock database");
                        return;
                    };
                    for leftover in leftovers {
                        let path_str = leftover.to_string_lossy().to_string();
                        let message = "leftover idam sidecar found on startup";
                        match guard.has_error_log_entry("startup", Some(&path_str), message) {
                            Ok(true) => continue,
                            Ok(false) => {}
                            Err(e) => {
                                eprintln!("warn: ErrorLog dedupe check failed: {e}");
                                continue;
                            }
                        }
                        if let Err(log_err) = guard.insert_error_log(
                            "startup",
                            None,
                            Some(&path_str),
                            message,
                            Some("scan for .idam-bak / .idam-tmp-* after crash mid-overwrite"),
                        ) {
                            eprintln!("warn: ErrorLog for leftover sidecar: {log_err}");
                        } else {
                            eprintln!("warn: leftover idam sidecar: {path_str}");
                        }
                    }
                });
            }

            let queue_settings = settings_store.load().unwrap_or_default();
            let queue = Arc::new(TaskQueue::from_settings(&queue_settings));
            // Workers read it, so it comes before the first job
            let settings_managed: ManagedSettingsStore = Mutex::new(settings_store);
            app.manage(settings_managed);
            // #34 recover running→queued once after DB init, then resume if work remains
            match queue.bind_database(Arc::clone(&db)) {
                Ok(()) => {
                    if let Err(e) = queue.resume_if_pending(app.handle().clone(), Arc::clone(&db)) {
                        eprintln!("warn: task queue resume failed: {e}");
                        if let Ok(guard) = db.lock() {
                            if let Err(log_err) = guard.insert_error_log(
                                "queue",
                                None,
                                None,
                                &format!("task queue resume failed: {e}"),
                                None,
                            ) {
                                eprintln!("warn: ErrorLog after resume failure: {log_err}");
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("warn: task queue recovery failed: {e}");
                    if let Ok(guard) = db.lock() {
                        if let Err(log_err) = guard.insert_error_log(
                            "queue",
                            None,
                            None,
                            &format!("task queue recovery failed: {e}"),
                            None,
                        ) {
                            eprintln!("warn: ErrorLog after recovery failure: {log_err}");
                        }
                    }
                }
            }
            // #111: startup auto-backup then background daily scheduler
            {
                let startup_store = Mutex::new(SettingsStore::new(&app_data_dir));
                match db_backup::maybe_run_auto_backup(
                    &db,
                    &startup_store,
                    db_backup::AutoBackupTrigger::Startup,
                ) {
                    Ok(Some(result)) => {
                        eprintln!(
                            "info: startup database backup created at {}",
                            result.path
                        );
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("warn: startup database backup failed: {e:#}");
                        if let Ok(guard) = db.lock() {
                            let _ = guard.insert_error_log(
                                "backup",
                                None,
                                None,
                                "startup database backup failed",
                                Some(&format!("{e:#}")),
                            );
                        }
                    }
                }
                db_backup::spawn_backup_scheduler(Arc::clone(&db), app.handle().clone());
                follows::spawn_follow_scheduler(Arc::clone(&db), app_data_dir.clone());
            }

            let db: ManagedDatabase = db;
            let queue: ManagedTaskQueue = queue;
            app.manage(db);
            app.manage(WatcherManager::new());
            app.manage(queue);

            // #86: links that arrive later, then the one that started the program
            app.manage(browser_links::LinkNotices::default());
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    browser_links::handle(&handle, url);
                }
            });
            for url in app.deep_link().get_current().ok().flatten().unwrap_or_default() {
                browser_links::handle(app.handle(), url);
            }
            // Installers register idam://; an AppImage has none and must do it itself
            #[cfg(target_os = "linux")]
            if std::env::var_os("APPIMAGE").is_some() {
                if let Err(e) = app.deep_link().register_all() {
                    app_log::warn(&format!("idam:// registration failed: {e}"));
                }
            }

            // Everything the watcher needs is ready. A network folder can take a while to
            // turn out missing, which must not hold up the window
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let db = handle.state::<ManagedDatabase>();
                let watcher = handle.state::<WatcherManager>();
                watcher.start_on_launch(
                    &pipeline::load_settings(&handle),
                    Some(handle.clone()),
                    Arc::clone(&db),
                    Arc::clone(&handle.state::<ManagedTaskQueue>()),
                    watcher::WatcherOptions::default(),
                );
                if let Some(problem) = watcher.status().problem {
                    commands::persist_settings_warning(&db, &problem);
                    browser_links::notify(&handle, false, problem);
                }
                let _ = handle.emit(watcher::status_event_name, ());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::scan_multiple_directories_command,
            commands::get_all_files_command,
            commands::query_library_command,
            commands::list_filtered_file_ids_command,
            commands::batch_edit_files_metadata_command,
            commands::query_library_pending_counts_command,
            commands::get_scrape_choice_pending_command,
            commands::backfill_media_info_command,
            commands::cancel_backfill_media_info_command,
            commands::query_codec_distribution_command,
            commands::get_file_detail_command,
            commands::open_with_default_player_command,
            commands::reveal_in_explorer_command,
            commands::set_file_rating_command,
            commands::list_tags_command,
            commands::list_studios_command,
            commands::list_tag_categories_command,
            commands::list_actor_categories_command,
            commands::list_studio_categories_command,
            commands::get_folder_tree_command,
            commands::scrape_file_command,
            commands::apply_scrape_candidate_command,
            commands::update_file_metadata_command,
            commands::generate_preview_command,
            commands::check_ffmpeg_available_command,
            commands::get_settings_command,
            commands::save_settings_command,
            commands::regenerate_assets_command,
            commands::start_watcher_command,
            commands::stop_watcher_command,
            commands::get_watcher_status_command,
            commands::answer_waiting_videos_command,
            commands::get_task_queue_status_command,
            commands::retry_task_command,
            commands::test_connectivity_command,
            commands::canonicalize_path_command,
            commands::get_error_logs_command,
            commands::clear_error_logs_command,
            commands::enqueue_pipeline_jobs_command,
            commands::organize_eligible_files_command,
            commands::resolve_suspected_duplicate_command,
            commands::list_duplicate_tombstones_command,
            commands::remove_duplicate_tombstone_command,
            commands::preview_output_template_command,
            commands::test_number_rules_command,
            commands::resolve_path_collision_command,
            commands::preview_batch_organize_command,
            commands::execute_batch_organize_command,
            commands::undo_last_organize_batch_command,
            commands::get_last_undoable_organize_batch_command,
            commands::unlock_metadata_field_command,
            commands::lock_metadata_field_command,
            commands::get_undoable_metadata_batch_command,
            commands::undo_metadata_change_batch_for_file_command,
            commands::list_metadata_merge_pending_command,
            commands::resolve_metadata_merge_pending_command,
            commands::list_field_provenance_command,
            commands::list_database_backups_command,
            commands::create_database_backup_command,
            commands::restore_database_backup_command,
            commands::get_backup_dir_command,
            commands::check_missing_files_command,
            commands::cleanup_missing_files_command,
            library_commands::list_smart_lists_command,
            library_commands::create_smart_list_command,
            library_commands::update_smart_list_command,
            library_commands::delete_smart_list_command,
            library_commands::preview_name_merge_command,
            library_commands::merge_names_command,
            library_commands::last_name_merge_command,
            library_commands::undo_name_merge_command,
            library_commands::duplicate_report_command,
            library_commands::reclaim_duplicate_command,
            library_commands::reclaim_leftover_command,
            library_commands::health_report_command,
            library_commands::taste_profile_command,
            library_commands::play_wall_command,
            library_commands::prepare_playback_command,
            library_commands::record_play_command,
            library_commands::list_subtitles_command,
            library_commands::load_subtitle_command,
            library_commands::choose_subtitle_command,
            library_commands::find_online_subtitles_command,
            library_commands::download_online_subtitle_command,
            library_commands::library_data_version_command,
            library_commands::ai_connection_command,
            library_commands::list_ai_tag_batches_command,
            library_commands::undo_ai_tag_batch_command,
            library_commands::list_follows_command,
            library_commands::search_follow_candidates_command,
            library_commands::follow_command,
            library_commands::unfollow_command,
            library_commands::check_follows_command,
            library_commands::follow_feed_command,
            library_commands::list_releases_command,
            library_commands::count_new_releases_command,
            library_commands::set_release_status_command,
            library_commands::add_wanted_number_command,
            browser_links::take_link_notices_command,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// A folder for the running test. Each test has its own thread, and the folder goes
/// with it, also when the test fails
#[cfg(test)]
pub(crate) fn test_dir() -> std::path::PathBuf {
    thread_local! {
        #[allow(non_upper_case_globals)]
        static folder: tempfile::TempDir = tempfile::Builder::new()
            .prefix("idam-test-")
            .tempdir()
            .expect("tempdir");
    }
    folder.with(|dir| dir.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{
        format_database_init_error, ManagedDatabase, ManagedSettingsStore, ManagedTaskQueue,
    };
    use crate::database::Database;
    use crate::settings::SettingsStore;
    use crate::task_queue::TaskQueue;
    use std::any::TypeId;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn managed_settings_type_is_mutex_not_arc_mutex() {
        // Guards the B1 footgun: Arc<Mutex<SettingsStore>> compiles in commands
        // (both have .lock) but try_state / invoke fail at runtime.
        assert_eq!(
            TypeId::of::<ManagedSettingsStore>(),
            TypeId::of::<Mutex<SettingsStore>>()
        );
        assert_ne!(
            TypeId::of::<ManagedSettingsStore>(),
            TypeId::of::<Arc<Mutex<SettingsStore>>>()
        );
        // Same contract pipeline::load_settings relies on via try_state
        assert_eq!(
            TypeId::of::<ManagedDatabase>(),
            TypeId::of::<Arc<Mutex<Database>>>()
        );
        assert_eq!(
            TypeId::of::<ManagedTaskQueue>(),
            TypeId::of::<Arc<TaskQueue>>()
        );
    }

    /// A job resumed before this would run with default settings and move files elsewhere
    #[test]
    fn settings_are_ready_before_unfinished_jobs_resume() {
        let source = include_str!("lib.rs");
        let at = |code: &str| source.find(code).expect(code);
        assert!(at("app.manage(settings_managed)") < at("queue.resume_if_pending("));
    }

    /// The start asks for all of these, and a missing one would only show at run time
    #[test]
    fn the_watcher_starts_after_everything_it_needs() {
        let source = include_str!("lib.rs");
        let at = |code: &str| source.find(code).expect(code);
        for ready in [
            "app.manage(settings_managed)",
            "app.manage(db)",
            "app.manage(WatcherManager::new())",
            "app.manage(queue)",
            "app.manage(browser_links::LinkNotices::default())",
        ] {
            assert!(at(ready) < at("watcher.start_on_launch("), "{ready}");
        }
    }

    /// Opening the library upgrades it, and an older version cannot open it afterwards
    #[test]
    fn an_older_library_is_copied_before_it_is_opened() {
        let source = include_str!("lib.rs");
        let at = |code: &str| source.find(code).expect(code);
        assert!(at("db_backup::backup_before_upgrade(") < at("match Database::new(db_path"));
    }

    #[test]
    fn a_test_leaves_no_files_behind() {
        let left = std::thread::spawn(|| {
            let dir = crate::test_dir();
            std::fs::write(dir.join("clip.mp4"), b"x").expect("write");
            dir
        });
        assert!(!left.join().expect("test thread").exists());
    }

    #[test]
    fn format_database_init_error_includes_path_and_error() {
        let path = PathBuf::from("/tmp/broken.db");
        let msg = format_database_init_error(&path, &"file is not a database");
        assert!(msg.contains("/tmp/broken.db"));
        assert!(msg.contains("file is not a database"));
        assert!(msg.contains("無法初始化資料庫"));
    }

    #[test]
    fn database_new_fails_on_garbage_file() {
        let path = crate::test_dir().join(format!(
            "corrupt-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&path, b"this is not a sqlite database").expect("write garbage");
        let err = match Database::new(path.to_str().expect("utf8")) {
            Ok(_) => panic!("corrupt db should fail to open"),
            Err(e) => e,
        };
        let msg = format_database_init_error(&path, &err);
        assert!(msg.contains("無法初始化資料庫"));
        assert!(msg.contains(path.to_str().unwrap()));
        let _ = std::fs::remove_file(&path);
    }
}
