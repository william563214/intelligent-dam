//! Command-layer integration tests against temporary SQLite + settings.
//!
//! Uses injected State-style handles (`Arc<Mutex<Database>>`, etc.) rather than
//! a full UI. tauri-driver WebDriver E2E is intentionally deferred (see #35).
//!
//! Windows: `build.rs` embeds Common-Controls v6 so this harness can load
//! (avoids STATUS_ENTRYPOINT_NOT_FOUND via TaskDialogIndirect / comctl32).

#![allow(clippy::field_reassign_with_default)]

use intelligent_dam_lib::test_support::{
    add_file_tag, check_missing_files, cleanup_missing_files, clear_error_logs, clear_file_tags,
    current_schema_user_version, enqueue_pipeline_jobs, get_all_files,
    get_error_logs, get_error_logs_filtered, get_file_detail, get_file_tags, get_folder_tree,
    get_or_create_tag, get_settings, heal_identity_override, insert_error_log,
    is_same_file_identity, list_actor_categories, list_duplicate_tombstones,
    list_studio_categories, list_tag_categories, move_file_overwrite_via_copy,
    missing_reconcile_test_hooks, overwrite_fault, path_collision_tx_fault,
    preview_output_template, query_library, read_fs_file_id, recover_pending_moves,
    regenerate_assets, remove_duplicate_tombstone, resolve_path_collision,
    resolve_path_collision_with_trash,
    resolve_suspected_duplicate, resolve_suspected_duplicate_with_enqueue, save_settings,
    scan_directory, scan_multiple_directories, write_phashes, AppSettings, CategoryListQuery,
    CategorySortBy, CategorySortDir, Database, LibraryQuery, Metadata, MissingCleanupOptions,
    PipelineOptions, RegenerateAssetsRequest, ResolvePathCollisionOutcome,
    ResolveSuspectedOutcome, SettingsStore, TaskQueue,
};
use std::time::Duration;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

struct Fixture {
    db: Arc<Mutex<Database>>,
    settings: Mutex<SettingsStore>,
    queue: Arc<TaskQueue>,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = temp.path().join("intelligent_dam.db");
        let db = Database::new(db_path.to_str().expect("utf8")).expect("open db");
        let settings = SettingsStore::new(temp.path());
        let queue = TaskQueue::with_concurrency(1);
        Self {
            db: Arc::new(Mutex::new(db)),
            settings: Mutex::new(settings),
            queue: Arc::new(queue),
            _temp: temp,
        }
    }

    fn temp(&self) -> &std::path::Path {
        self._temp.path()
    }
}

#[test]
fn fresh_temp_db_applies_user_version_migrations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("fresh.db");
    let db = Database::new(path.to_str().expect("utf8")).expect("open");
    let version = db.read_user_version().expect("user_version");
    assert_eq!(version, current_schema_user_version());
    assert_eq!(current_schema_user_version(), 22);
}

#[test]
fn settings_roundtrip_and_load_defaults() {
    let fx = Fixture::new();
    let loaded = get_settings(&fx.settings).expect("default load");
    assert!(loaded.scan_directories.is_empty());
    assert!(loaded.scan_compute_phash);
    assert_eq!(loaded.queue_concurrency, 2);
    assert_eq!(loaded.queue_max_attempts, 3);
    assert!(!loaded.scan_force_rescan);

    let scan_dir = fx.temp().join("library");
    fs::create_dir_all(&scan_dir).expect("mkdir");
    let mut settings = AppSettings::default();
    settings.scan_directories = vec![scan_dir.to_string_lossy().to_string()];
    settings.stashdb_url = "https://example.test".to_string();
    settings.scan_compute_phash = false;
    settings.queue_concurrency = 4;
    settings.queue_max_attempts = 5;
    settings.scan_exclude_patterns = vec![".part".to_string()];
    settings.scan_force_rescan = true;

    let saved = save_settings(&fx.settings, settings).expect("save");
    assert_eq!(saved.stashdb_url, "https://example.test");
    assert_eq!(saved.scan_directories.len(), 1);
    assert!(!saved.scan_compute_phash);
    assert_eq!(saved.queue_concurrency, 4);
    assert_eq!(saved.queue_max_attempts, 5);
    assert!(saved.scan_force_rescan);

    let again = get_settings(&fx.settings).expect("reload");
    assert_eq!(again.stashdb_url, "https://example.test");
    assert_eq!(again.scan_directories, saved.scan_directories);
    assert!(!again.scan_compute_phash);
    assert_eq!(again.queue_concurrency, 4);
    assert_eq!(again.scan_exclude_patterns, vec![".part".to_string()]);
}

#[tokio::test]
async fn scan_skips_excluded_and_unchanged_without_force() {
    let fx = Fixture::new();
    let media = fx.temp().join("media_exclude");
    let samples = media.join("samples");
    fs::create_dir_all(&samples).expect("mkdir");
    fs::write(media.join("keep.mp4"), b"keep").expect("write");
    fs::write(samples.join("skip.mp4"), b"skip").expect("write");

    let mut settings = AppSettings::default();
    settings.scan_exclude_patterns = vec!["**/samples/**".to_string()];
    settings.scan_compute_phash = false;
    settings.scan_generate_cover = false;
    settings.scan_generate_sprite = false;
    settings.scan_force_rescan = false;

    let first = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("scan");
    assert_eq!(first.imported_count, 1);
    // Only-new skips ready rows that already have a phash; seed one so the
    // second pass exercises the unchanged-skip path (phash was disabled).
    {
        let db = fx.db.lock().expect("lock");
        db.update_file_phash(first.file_ids[0], "0123456789abcdef")
            .expect("seed phash");
    }

    let second = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("rescan only-new");
    assert_eq!(second.imported_count, 0, "unchanged file should be skipped");

    settings.scan_force_rescan = true;
    let forced = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("force rescan");
    assert_eq!(forced.imported_count, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_stays_usable_during_a_large_scan() {
    let fx = Fixture::new();
    let media = fx.temp().join("large");
    fs::create_dir_all(&media).expect("mkdir");
    let total = 1000;
    for i in 0..total {
        fs::write(media.join(format!("video-{i}.mp4")), b"x").expect("write");
    }
    let mut settings = AppSettings::default();
    settings.scan_compute_phash = false;
    settings.scan_generate_cover = false;
    settings.scan_generate_sprite = false;

    let db = Arc::clone(&fx.db);
    let reader = std::thread::spawn(move || loop {
        let count = db.lock().expect("lock").list_indexed_file_paths().expect("list").len();
        if count > 0 {
            return count;
        }
        std::thread::sleep(Duration::from_micros(200));
    });
    let media = media.to_string_lossy().to_string();
    let scan = scan_directory(media, &fx.db, &fx.queue, &settings, None)
        .await
        .expect("scan");
    assert_eq!(scan.imported_count, total);
    let first_seen = reader.join().expect("reader");
    assert!(first_seen < total, "waited for all {first_seen} files");
}

#[tokio::test]
async fn scan_restores_missing_file_when_only_new() {
    // External drive unplug/replug: missing row must return to ready (#96 B3)
    let fx = Fixture::new();
    let media = fx.temp().join("media_missing");
    fs::create_dir_all(&media).expect("mkdir");
    let video = media.join("drive.mp4");
    fs::write(&video, b"drive").expect("write");

    let mut settings = AppSettings::default();
    settings.scan_compute_phash = false;
    settings.scan_generate_cover = false;
    settings.scan_generate_sprite = false;
    settings.scan_force_rescan = false;

    let first = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("first scan");
    assert_eq!(first.imported_count, 1);
    let file_id = first.file_ids[0];
    {
        let db = fx.db.lock().expect("lock");
        db.update_file_phash(file_id, "abcdef0123456789")
            .expect("seed phash");
        db.update_file_status(file_id, "missing")
            .expect("mark missing");
    }

    let restored = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("rescan restores missing");
    assert_eq!(restored.imported_count, 1);
    let row = {
        let db = fx.db.lock().expect("lock");
        db.get_file_by_id(file_id).expect("row")
    };
    assert_eq!(row.status, "ready");
}

#[tokio::test]
async fn scan_compute_phash_off_leaves_ready() {
    // Disabled phash must not leave newly scanned rows in processing (#96 B2)
    let fx = Fixture::new();
    let media = fx.temp().join("media_nophash");
    fs::create_dir_all(&media).expect("mkdir");
    fs::write(media.join("clip.mp4"), b"clip").expect("write");

    let mut settings = AppSettings::default();
    settings.scan_compute_phash = false;
    settings.scan_generate_cover = false;
    settings.scan_generate_sprite = false;

    let result = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("scan");
    assert_eq!(result.imported_count, 1);
    let row = {
        let db = fx.db.lock().expect("lock");
        db.get_file_by_id(result.file_ids[0]).expect("row")
    };
    assert_eq!(row.status, "ready");
    assert!(row.phash.as_ref().map(|h| h.is_empty()).unwrap_or(true));
}

#[tokio::test]
async fn regenerate_assets_rejects_empty_selection() {
    let fx = Fixture::new();
    let settings = AppSettings::default();
    let err = regenerate_assets(
        &fx.db,
        &fx.queue,
        &settings,
        RegenerateAssetsRequest {
            file_ids: vec![],
            compute_phash: false,
            generate_cover: false,
            generate_sprite: false,
            force: false,
        },
        None,
    )
    .await
    .expect_err("empty selection");
    assert!(err.contains("至少"), "{err}");
}

#[tokio::test]
async fn scan_ingest_lists_files_and_rejects_empty_multi_scan() {
    let fx = Fixture::new();
    let media = fx.temp().join("media");
    fs::create_dir_all(&media).expect("mkdir");
    // Non-video files are ignored; phash may fail on a tiny stub and that is fine.
    let video = media.join("clip.mp4");
    fs::write(&video, b"not a real video").expect("write video stub");
    let ignored = media.join("notes.txt");
    fs::write(&ignored, b"skip me").expect("write txt");

    let settings = AppSettings::default();
    let err = scan_multiple_directories(Vec::new(), &fx.db, &fx.queue, &settings, None)
        .await
        .expect_err("empty paths");
    assert!(err.contains("No directories provided"), "{err}");

    let result = scan_directory(
        media.to_string_lossy().to_string(),
        &fx.db,
        &fx.queue,
        &settings,
        None,
    )
    .await
    .expect("scan");
    assert_eq!(result.imported_count, 1);
    assert_eq!(result.file_ids.len(), 1);

    let files = get_all_files(&fx.db).expect("list");
    assert_eq!(files.len(), 1);
    assert!(
        std::path::Path::new(&files[0].file.path).ends_with("clip.mp4"),
        "path={}",
        files[0].file.path
    );
}

#[test]
fn get_file_detail_command_returns_row_or_none() {
    let fx = Fixture::new();
    let media = fx.temp().join("detail.mp4");
    fs::write(&media, b"stub-detail").expect("write");
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(media.to_str().expect("utf8"), 11, None)
            .expect("upsert");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("Detail Clip".into()),
            studio: Some("StudioD".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta");
        db.mark_file_organized(id).expect("organized");
        id
    };

    let missing = get_file_detail(&fx.db, 9_999_999).expect("query missing");
    assert!(missing.is_none());

    let detail = get_file_detail(&fx.db, file_id)
        .expect("query")
        .expect("present");
    assert_eq!(detail.item.file.id, file_id);
    assert_eq!(
        detail
            .item
            .metadata
            .as_ref()
            .and_then(|m| m.title.as_deref()),
        Some("Detail Clip")
    );
    assert_eq!(
        detail
            .item
            .metadata
            .as_ref()
            .and_then(|m| m.studio.as_deref()),
        Some("StudioD")
    );
    assert!(detail.item.organized_at.is_some());
    assert!(!detail.item.metadata_merge_pending);
    assert!(!detail.item.scrape_choice_pending);
}

#[test]
fn get_file_detail_reconciles_only_that_file_id() {
    // #141 N-c: command path must single-file reconcile, not whole-library
    let fx = Fixture::new();
    let present = fx.temp().join("present-detail.mp4");
    fs::write(&present, b"stub").expect("write present");
    let (present_id, absent_id) = {
        let db = fx.db.lock().expect("lock");
        let (pid, _) = db
            .upsert_file(present.to_str().expect("utf8"), 8, None)
            .expect("present");
        let (aid, _) = db
            .upsert_file(
                fx.temp()
                    .join("absent-detail-xyz.mp4")
                    .to_str()
                    .expect("utf8"),
                9,
                None,
            )
            .expect("absent");
        (pid, aid)
    };

    let detail = get_file_detail(&fx.db, present_id)
        .expect("query")
        .expect("present");
    assert_eq!(detail.item.file.status, "ready");
    {
        let db = fx.db.lock().expect("lock");
        assert_eq!(
            db.get_file_by_id(absent_id).expect("absent row").status,
            "ready",
            "sibling without disk path must stay ready"
        );
    }

    fs::remove_file(&present).expect("unlink");
    let after = get_file_detail(&fx.db, present_id)
        .expect("query after")
        .expect("present");
    assert_eq!(after.item.file.status, "missing");
    {
        let db = fx.db.lock().expect("lock");
        assert_eq!(
            db.get_file_by_id(absent_id).expect("absent row").status,
            "ready"
        );
    }
}

#[test]
fn tag_crud_via_command_wrappers() {
    let fx = Fixture::new();
    let media = fx.temp().join("tagged.mp4");
    fs::write(&media, b"stub").expect("write");

    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(media.to_str().expect("utf8"), 4, None)
            .expect("upsert");
        id
    };

    let tag_id = get_or_create_tag(&fx.db, "outdoor", Some("Tag".to_string())).expect("create");
    let again = get_or_create_tag(&fx.db, "outdoor", Some("Tag".to_string())).expect("idempotent");
    assert_eq!(tag_id, again);

    add_file_tag(&fx.db, file_id, tag_id, 1.0).expect("attach");
    let tags = get_file_tags(&fx.db, file_id).expect("list");
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "outdoor");

    clear_file_tags(&fx.db, file_id).expect("clear");
    let empty = get_file_tags(&fx.db, file_id).expect("list empty");
    assert!(empty.is_empty());

    // Error path: attach to missing file should fail under FK
    let missing = add_file_tag(&fx.db, 9_999_999, tag_id, 1.0);
    assert!(missing.is_err(), "expected FK failure, got {missing:?}");
}

#[test]
fn category_list_commands_match_library_filters() {
    let fx = Fixture::new();
    let media_a = fx.temp().join("a.mp4");
    let media_b = fx.temp().join("b.mp4");
    fs::write(&media_a, b"a").expect("write a");
    fs::write(&media_b, b"b").expect("write b");

    let (file_a, file_b, tag_id, actor_id) = {
        let db = fx.db.lock().expect("lock");
        let (a, _) = db
            .upsert_file(media_a.to_str().expect("utf8"), 4, None)
            .expect("upsert a");
        let (b, _) = db
            .upsert_file(media_b.to_str().expect("utf8"), 5, None)
            .expect("upsert b");
        db.update_metadata(&Metadata {
            file_id: a,
            title: Some("A".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta a");
        db.update_metadata(&Metadata {
            file_id: b,
            title: Some("B".into()),
            studio: Some("StudioX".into()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .expect("meta b");
        let tag_id = db
            .get_or_create_tag("Cool", Some("Tag".into()))
            .expect("tag");
        let actor_id = db
            .get_or_create_tag("Ann", Some("Actor".into()))
            .expect("actor");
        db.add_file_tag(a, tag_id, 1.0).expect("tag a");
        db.add_file_tag(a, actor_id, 1.0).expect("actor a");
        db.add_file_tag(b, actor_id, 1.0).expect("actor b");
        (a, b, tag_id, actor_id)
    };
    let _ = (file_a, file_b);

    let tags = list_tag_categories(&fx.db, CategoryListQuery::default()).expect("tags");
    let cool = tags.iter().find(|t| t.name == "Cool").expect("Cool");
    assert_eq!(cool.id, Some(tag_id));
    assert_eq!(cool.file_count, 1);

    let actors = list_actor_categories(
        &fx.db,
        CategoryListQuery {
            sort_by: Some(CategorySortBy::Name),
            sort_dir: Some(CategorySortDir::Asc),
            ..CategoryListQuery::default()
        },
    )
    .expect("actors");
    let ann = actors.iter().find(|t| t.name == "Ann").expect("Ann");
    assert_eq!(ann.id, Some(actor_id));
    assert_eq!(ann.file_count, 2);

    let studios = list_studio_categories(&fx.db, CategoryListQuery::default()).expect("studios");
    assert_eq!(studios.len(), 1);
    assert_eq!(studios[0].name, "StudioX");
    assert_eq!(studios[0].file_count, 2);

    let by_studio = query_library(
        &fx.db,
        LibraryQuery {
            studio: Some("StudioX".into()),
            ..LibraryQuery::default()
        },
    )
    .expect("query studio");
    assert_eq!(by_studio.total, studios[0].file_count);

    let by_tag = query_library(
        &fx.db,
        LibraryQuery {
            tag_ids: vec![tag_id],
            ..LibraryQuery::default()
        },
    )
    .expect("query tag");
    assert_eq!(by_tag.total, cool.file_count);
}

#[test]
fn folder_tree_command_matches_library_path_prefix() {
    let fx = Fixture::new();
    let videos = fx.temp().join("videos");
    let movies = videos.join("movies");
    fs::create_dir_all(&movies).expect("mkdir");
    let root_clip = videos.join("root.mp4");
    let nested_clip = movies.join("nested.mp4");
    let orphan_dir = fx.temp().join("orphan");
    fs::create_dir_all(&orphan_dir).expect("mkdir orphan");
    let orphan_clip = orphan_dir.join("solo.mp4");
    fs::write(&root_clip, b"r").expect("write root");
    fs::write(&nested_clip, b"n").expect("write nested");
    fs::write(&orphan_clip, b"o").expect("write orphan");

    {
        let db = fx.db.lock().expect("lock");
        let _ = db
            .upsert_file(root_clip.to_str().expect("utf8"), 1, None)
            .expect("upsert root");
        let _ = db
            .upsert_file(nested_clip.to_str().expect("utf8"), 1, None)
            .expect("upsert nested");
        let _ = db
            .upsert_file(orphan_clip.to_str().expect("utf8"), 1, None)
            .expect("upsert orphan");
    }

    let settings = AppSettings {
        scan_directories: vec![videos.to_str().expect("utf8").to_string()],
        ..AppSettings::default()
    };
    save_settings(&fx.settings, settings).expect("save settings");

    let tree = get_folder_tree(&fx.db, &fx.settings).expect("folder tree");
    // Node path uses Files.path spelling so pathPrefix matches query_library
    let videos_node = tree
        .iter()
        .find(|n| !n.synthetic && n.name == "videos")
        .expect("videos root");
    assert_eq!(videos_node.direct_count, 1);
    assert_eq!(videos_node.total_count, 2);
    let movies_node = videos_node
        .children
        .iter()
        .find(|n| n.name == "movies")
        .expect("movies");
    assert_eq!(movies_node.total_count, 1);

    let by_videos = query_library(
        &fx.db,
        LibraryQuery {
            path_prefix: Some(videos_node.path.clone()),
            ..LibraryQuery::default()
        },
    )
    .expect("query videos");
    assert_eq!(by_videos.total, videos_node.total_count);

    let by_movies = query_library(
        &fx.db,
        LibraryQuery {
            path_prefix: Some(movies_node.path.clone()),
            ..LibraryQuery::default()
        },
    )
    .expect("query movies");
    assert_eq!(by_movies.total, movies_node.total_count);

    let other = tree.iter().find(|n| n.synthetic).expect("其他");
    assert_eq!(other.total_count, 1);
}

#[test]
fn error_log_insert_list_clear() {
    let fx = Fixture::new();
    let id = insert_error_log(
        &fx.db,
        "scrape",
        None,
        Some("/tmp/missing.mp4"),
        "scrape failed",
        Some("no network in test"),
    )
    .expect("insert");
    assert!(id > 0);

    let logs = get_error_logs(&fx.db, Some(10)).expect("list");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].category, "scrape");
    assert_eq!(logs[0].level, "error");
    assert!(logs[0].message.contains("scrape failed"));

    let cleared = clear_error_logs(&fx.db).expect("clear");
    assert_eq!(cleared, 1);
    assert!(get_error_logs(&fx.db, None).expect("list").is_empty());
}

#[test]
fn error_log_list_filters_by_level() {
    let fx = Fixture::new();
    {
        let guard = fx.db.lock().unwrap();
        guard
            .insert_error_log_with_level("scrape", None, None, "e", None, "error")
            .expect("e");
        guard
            .insert_error_log_with_level("scrape", None, None, "w", None, "warn")
            .expect("w");
    }
    let warns = get_error_logs_filtered(&fx.db, Some(10), Some("warn".into()))
        .expect("warns");
    assert_eq!(warns.len(), 1);
    assert_eq!(warns[0].message, "w");
    assert_eq!(warns[0].level, "warn");
}

#[test]
fn enqueue_pipeline_empty_noop_and_skips_unknown_file_ids() {
    let fx = Fixture::new();
    let settings = AppSettings::default();

    // app: None binds DB without starting workers (no network / ffmpeg side effects)
    let empty = enqueue_pipeline_jobs(
        None,
        &fx.db,
        &fx.queue,
        &settings,
        Vec::new(),
        PipelineOptions::default(),
    )
    .expect("empty ok");
    assert_eq!(empty.enqueued, 0);
    assert!(empty.job_ids.is_empty());

    let noop = enqueue_pipeline_jobs(
        None,
        &fx.db,
        &fx.queue,
        &settings,
        vec![1],
        PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: false,
        },
    )
    .expect_err("noop");
    assert!(noop.contains("disable all steps"), "{noop}");

    let skipped = enqueue_pipeline_jobs(
        None,
        &fx.db,
        &fx.queue,
        &settings,
        vec![42],
        PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: true,
        },
    )
    .expect("missing id skipped");
    assert_eq!(skipped.enqueued, 0);
    assert_eq!(skipped.skipped, 1);
}

/// A drive that is not plugged in used to look like an empty folder
#[tokio::test]
async fn scan_reports_folders_it_could_not_read() {
    let fx = Fixture::new();
    let media = fx.temp().join("media");
    fs::create_dir_all(&media).unwrap();
    fs::write(media.join("a.mp4"), b"a").unwrap();
    let gone = fx.temp().join("unplugged");
    let settings = AppSettings {
        scan_compute_phash: false,
        scan_generate_cover: false,
        scan_generate_sprite: false,
        ..AppSettings::default()
    };
    let paths = [&gone, &media].map(|p| p.to_string_lossy().to_string());
    let scan = scan_multiple_directories(paths.to_vec(), &fx.db, &fx.queue, &settings, None)
        .await
        .unwrap();
    assert_eq!((scan.imported_count, scan.unreadable_count), (1, 1));
    let logs = fx.db.lock().unwrap().list_error_logs(5).unwrap();
    assert!(logs.iter().any(|l| l.message.contains("unplugged")), "{logs:?}");
}

#[test]
fn enqueue_pipeline_queues_existing_on_disk_file() {
    let fx = Fixture::new();

    let media = fx.temp().join("queue_me.mp4");
    fs::write(&media, b"stub").expect("write");
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(media.to_str().expect("utf8"), 4, None)
            .expect("upsert");
        id
    };

    // Preview-only avoids scrape/network; workers are not started (app: None).
    let result = enqueue_pipeline_jobs(
        None,
        &fx.db,
        &fx.queue,
        &AppSettings::default(),
        vec![file_id],
        PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: true,
        },
    )
    .expect("enqueue");
    assert_eq!(result.enqueued, 1);
    assert_eq!(result.job_ids.len(), 1);

    // Second enqueue of same file should skip while still queued.
    let again = enqueue_pipeline_jobs(
        None,
        &fx.db,
        &fx.queue,
        &AppSettings::default(),
        vec![file_id],
        PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: true,
        },
    )
    .expect("skip active");
    assert_eq!(again.enqueued, 0);
    assert_eq!(again.skipped, 1);

    // The waiting preview does not organize, so this request still counts
    let all = PipelineOptions {
        enable_scrape: true,
        enable_move: false,
        enable_preview: true,
    };
    let request = || {
        let settings = AppSettings::default();
        enqueue_pipeline_jobs(None, &fx.db, &fx.queue, &settings, vec![file_id], all.clone())
            .expect("organize")
    };
    let organize = request();
    assert_eq!((organize.enqueued, organize.skipped), (1, 0));
    let jobs = fx.db.lock().unwrap().list_jobs_with_status(&["queued"]).expect("jobs");
    let added = jobs.iter().find(|j| j.id == organize.job_ids[0] as i64).expect("job");
    assert!(added.payload.contains("\"enable_scrape\":true"), "{}", added.payload);
    assert!(added.payload.contains("\"enable_preview\":false"), "made twice: {}", added.payload);
    assert_eq!(request().enqueued, 0, "both jobs together already do it");
}

#[test]
fn resolve_suspected_confirm_ignore_and_errors() {
    let fx = Fixture::new();
    let keeper_path = fx.temp().join("cmd-keeper.mp4");
    let near_path = fx.temp().join("cmd-near.mp4");
    fs::write(&keeper_path, b"k").expect("write keeper");
    fs::write(&near_path, b"n").expect("write near");
    let keeper_path_str = keeper_path.to_string_lossy().to_string();
    let near_path_str = near_path.to_string_lossy().to_string();
    let (keeper, near) = {
        let db = fx.db.lock().expect("lock");
        let (keeper, _) = db
            .upsert_file(&keeper_path_str, 1, Some("0000000000000000".into()))
            .expect("keeper");
        let (near, _) = db
            .upsert_file(&near_path_str, 2, Some("000000000000000f".into()))
            .expect("near");
        db.mark_suspected_duplicate_atomic(near, keeper, 4)
            .expect("mark");
        (keeper, near)
    };

    let invalid = resolve_suspected_duplicate(&fx.db, &fx.queue, near, "nope");
    assert!(invalid.unwrap_err().contains("invalid action"));

    let not_suspected = resolve_suspected_duplicate(&fx.db, &fx.queue, keeper, "ignore");
    assert!(not_suspected
        .unwrap_err()
        .contains("not suspected_duplicate"));

    // Confirm path
    let confirmed =
        resolve_suspected_duplicate(&fx.db, &fx.queue, near, "confirm").expect("confirm");
    assert!(matches!(
        confirmed,
        ResolveSuspectedOutcome::Confirmed { file_id } if file_id == near
    ));
    {
        let db = fx.db.lock().expect("lock");
        assert!(db.get_file_by_id(near).is_err());
        assert!(db
            .get_duplicate_tombstone_by_path(&near_path_str)
            .expect("tombstone")
            .is_some());
    }

    // Fresh pair for ignore + no-pending
    let keeper2_path = fx.temp().join("cmd-keeper2.mp4");
    let near2_path = fx.temp().join("cmd-near2.mp4");
    fs::write(&keeper2_path, b"k2").expect("write k2");
    fs::write(&near2_path, b"n2").expect("write n2");
    let keeper2_path_str = keeper2_path.to_string_lossy().to_string();
    let near2_path_str = near2_path.to_string_lossy().to_string();
    let (keeper2, near2) = {
        let db = fx.db.lock().expect("lock");
        let (keeper2, _) = db
            .upsert_file(&keeper2_path_str, 3, Some("ffffffffffffffff".into()))
            .expect("k2");
        let (near2, _) = db
            .upsert_file(&near2_path_str, 4, Some("fffffffffffffffc".into()))
            .expect("n2");
        db.mark_suspected_duplicate_atomic(near2, keeper2, 2)
            .expect("mark2");
        (keeper2, near2)
    };

    let ignored = resolve_suspected_duplicate(&fx.db, &fx.queue, near2, "ignore").expect("ignore");
    match ignored {
        ResolveSuspectedOutcome::Ignored {
            file,
            pipeline_enqueued,
        } => {
            assert_eq!(file.file.id, near2);
            assert_eq!(file.file.status, "ready");
            assert!(!pipeline_enqueued);
        }
        other => panic!("expected Ignored, got {other:?}"),
    }

    {
        let db = fx.db.lock().expect("lock");
        db.update_file_status(near2, "suspected_duplicate")
            .expect("force status");
    }
    let no_pending = resolve_suspected_duplicate(&fx.db, &fx.queue, near2, "ignore");
    assert!(
        no_pending.unwrap_err().contains("no pending suspicion"),
        "expected no pending error"
    );
    let _ = keeper2;
}

/// A plain `pub fn` command runs on the UI thread and freezes the window while it waits
#[test]
fn commands_waiting_for_the_database_stay_off_the_ui_thread() {
    let source = include_str!("../src/commands.rs").replace("\r\n", "\n");
    let signatures: Vec<&str> = source
        .split("#[tauri::command]\npub fn ")
        .skip(1)
        .filter_map(|rest| rest.split('{').next())
        .collect();
    assert!(!signatures.is_empty());
    for signature in signatures {
        assert!(!signature.contains("Mutex<Database>"), "{signature}");
    }
}

/// Commands run side by side, so a second click can arrive while the first one still moves
#[test]
fn resolving_one_collision_twice_at_once_moves_the_file_once() {
    for _ in 0..20 {
        let fx = Fixture::new();
        let src = fx.temp().join("new.mp4");
        let taken = fx.temp().join("taken.mp4");
        fs::write(&src, b"new").unwrap();
        fs::write(&taken, b"old").unwrap();
        let id = {
            let db = fx.db.lock().unwrap();
            let (id, _) = db.upsert_file(src.to_str().unwrap(), 3, None).unwrap();
            db.mark_path_collision_atomic(id, taken.to_str().unwrap(), None).unwrap();
            id
        };
        let start = std::sync::Barrier::new(2);
        let resolve = || {
            start.wait();
            resolve_path_collision(&fx.db, &fx.queue, id, "suffix", false)
        };
        let results = std::thread::scope(|s| {
            let other = s.spawn(resolve);
            [resolve(), other.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
        let refused = results.into_iter().find_map(Result::err).unwrap();
        assert!(refused.contains("is not path_collision"), "{refused}");
        let path = fx.db.lock().unwrap().get_file_by_id(id).unwrap().path;
        assert!(Path::new(&path).is_file(), "{path}");
    }
}

/// An offline drive turns the status into missing, and back into ready on return
#[test]
fn a_suspicion_can_still_be_ignored_after_the_drive_was_offline() {
    for back_online in [false, true] {
        let fx = Fixture::new();
        let path = fx.temp().join("near.mp4");
        fs::write(&path, b"n").unwrap();
        let near = {
            let db = fx.db.lock().unwrap();
            let (keeper, _) = db
                .upsert_file("/videos/keeper.mp4", 1, Some("0000000000000000".into()))
                .unwrap();
            let (near, _) = db
                .upsert_file(path.to_str().unwrap(), 2, Some("000000000000000f".into()))
                .unwrap();
            db.mark_suspected_duplicate_atomic(near, keeper, 4).unwrap();
            db.update_file_status(near, "missing").unwrap();
            if back_online {
                assert!(db.reconcile_file_missing_status(near).unwrap());
            }
            near
        };

        resolve_suspected_duplicate(&fx.db, &fx.queue, near, "ignore").expect("ignore");

        let db = fx.db.lock().unwrap();
        assert!(db.get_pending_suspected_duplicate(near).unwrap().is_none());
        let status = db.get_file_by_id(near).unwrap().status;
        assert_eq!(status, if back_online { "ready" } else { "missing" });
    }
}

#[test]
fn confirm_failure_rolls_back_to_recoverable_state() {
    let fx = Fixture::new();
    let near_path = fx.temp().join("fail-near.mp4");
    fs::write(&near_path, b"n").expect("write");
    let keeper_path = fx.temp().join("fail-keeper.mp4");
    fs::write(&keeper_path, b"k").expect("write");
    let (keeper, near) = {
        let db = fx.db.lock().expect("lock");
        let (keeper, _) = db
            .upsert_file(
                keeper_path.to_str().unwrap(),
                1,
                Some("0000000000000000".into()),
            )
            .expect("k");
        let (near, _) = db
            .upsert_file(
                near_path.to_str().unwrap(),
                1,
                Some("000000000000000f".into()),
            )
            .expect("n");
        db.mark_suspected_duplicate_atomic(near, keeper, 4)
            .expect("mark");
        (keeper, near)
    };
    {
        let db = fx.db.lock().expect("lock");
        let err = db
            .confirm_suspected_duplicate_fail_after_resolve(near)
            .expect_err("injected fail");
        assert!(err.to_string().contains("injected"));
        assert!(db.get_file_by_id(near).is_ok(), "row must remain");
        assert_eq!(
            db.get_file_by_id(near).unwrap().status,
            "suspected_duplicate"
        );
        assert!(db.get_pending_suspected_duplicate(near).unwrap().is_some());
        assert!(db
            .get_duplicate_tombstone_by_path(near_path.to_str().unwrap())
            .unwrap()
            .is_none());
        // Recoverable: confirm can succeed after rollback
        db.confirm_suspected_duplicate(near).expect("retry confirm");
        assert!(db.get_file_by_id(near).is_err());
        assert!(db
            .get_duplicate_tombstone_by_path(near_path.to_str().unwrap())
            .unwrap()
            .is_some());
    }
    let _ = keeper;
}

#[test]
fn list_and_remove_duplicate_tombstones_commands() {
    let fx = Fixture::new();
    {
        let db = fx.db.lock().expect("lock");
        db.insert_duplicate_tombstone("/tmp/list-a.mp4", 10, Some("aa"), None)
            .expect("a");
        db.insert_duplicate_tombstone("/tmp/list-b.mp4", 20, None, None)
            .expect("b");
    }
    let list = list_duplicate_tombstones(&fx.db).expect("list");
    assert_eq!(list.len(), 2);
    let id = list[0].id;
    assert!(remove_duplicate_tombstone(&fx.db, id).expect("remove"));
    assert_eq!(list_duplicate_tombstones(&fx.db).expect("list2").len(), 1);
    assert!(!remove_duplicate_tombstone(&fx.db, id).expect("gone"));
}

#[test]
fn ignore_enqueues_pipeline_when_options_enabled() {
    let fx = Fixture::new();
    let near_path = fx.temp().join("enq-near.mp4");
    let keeper_path = fx.temp().join("enq-keeper.mp4");
    fs::write(&near_path, b"n").expect("write");
    fs::write(&keeper_path, b"k").expect("write");
    let near = {
        let db = fx.db.lock().expect("lock");
        let (keeper, _) = db
            .upsert_file(
                keeper_path.to_str().unwrap(),
                1,
                Some("ffffffffffffffff".into()),
            )
            .expect("k");
        let (near, _) = db
            .upsert_file(
                near_path.to_str().unwrap(),
                1,
                Some("fffffffffffffffc".into()),
            )
            .expect("n");
        db.mark_suspected_duplicate_atomic(near, keeper, 2)
            .expect("mark");
        near
    };
    let settings = AppSettings::default();
    let outcome = resolve_suspected_duplicate_with_enqueue(
        &fx.db,
        &fx.queue,
        near,
        "ignore",
        None,
        Some(&settings),
        Some(PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: true,
        }),
    )
    .expect("ignore+enqueue");
    match outcome {
        ResolveSuspectedOutcome::Ignored {
            pipeline_enqueued, ..
        } => assert!(pipeline_enqueued),
        other => panic!("expected Ignored, got {other:?}"),
    }
}

#[test]
fn deleting_keeper_restores_flagged_file_to_ready() {
    let fx = Fixture::new();
    let keeper_path = fx.temp().join("del-keeper.mp4");
    let near_path = fx.temp().join("del-near.mp4");
    fs::write(&keeper_path, b"k").expect("write");
    fs::write(&near_path, b"n").expect("write");
    let db = fx.db.lock().expect("lock");
    let (keeper, _) = db
        .upsert_file(
            keeper_path.to_str().expect("utf8"),
            1,
            Some("0000000000000000".into()),
        )
        .expect("keeper");
    let (near, _) = db
        .upsert_file(
            near_path.to_str().expect("utf8"),
            2,
            Some("000000000000000f".into()),
        )
        .expect("near");
    db.mark_suspected_duplicate_atomic(near, keeper, 4)
        .expect("mark");
    assert_eq!(
        db.get_file_by_id(near).unwrap().status,
        "suspected_duplicate"
    );
    db.delete_file_record(keeper).expect("delete keeper");
    assert_eq!(db.get_file_by_id(near).unwrap().status, "ready");
    assert!(db.get_pending_suspected_duplicate(near).unwrap().is_none());
}

#[test]
fn preview_output_template_renders_sample_with_helpers() {
    let preview = preview_output_template(
        "{{studio}}/{{format_date date \"YYYY\"}}_{{truncate title 6}}.{{ext}}",
        Some("/library"),
    )
    .expect("preview");
    assert!(
        preview.rendered_path.ends_with("StudioX/2024_Sam....mp4")
            || preview
                .rendered_path
                .replace('\\', "/")
                .ends_with("StudioX/2024_Sam....mp4"),
        "got {}",
        preview.rendered_path
    );
    assert_eq!(preview.base_dir, "/library");
}

#[test]
fn path_collision_suffix_skip_overwrite_flow() {
    let fx = Fixture::new();
    let media = fx.temp().join("lib");
    fs::create_dir_all(media.join("StudioA")).expect("mkdir");
    let occupied = media.join("StudioA").join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old-bytes").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");

    let (file_id, occupant_id) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 4, None)
            .expect("incoming");
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .expect("meta");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark collision");
        (id, occupant)
    };

    let denied = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", false);
    assert!(denied.is_err(), "overwrite needs confirm");

    let skip = resolve_path_collision(&fx.db, &fx.queue, file_id, "skip", false).expect("skip");
    match skip {
        ResolvePathCollisionOutcome::Skip { file } => {
            assert_eq!(file.file.id, file_id);
            assert_eq!(file.file.status, "ready");
            assert!(file.path_collision.is_none());
        }
        other => panic!("expected Skip, got {other:?}"),
    }
    assert!(incoming.exists());
    assert_eq!(fs::read(&occupied).unwrap(), b"old-bytes");

    {
        let db = fx.db.lock().expect("lock");
        db.mark_path_collision_atomic(file_id, occupied.to_str().expect("utf8"), Some(occupant_id))
            .expect("re-mark");
    }
    let suffix =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "suffix", false).expect("suffix");
    match suffix {
        ResolvePathCollisionOutcome::Suffix { file, new_path } => {
            assert_eq!(file.file.status, "ready");
            assert!(Path::new(&new_path).exists());
            assert!(
                new_path.contains("Demo_2"),
                "expected suffix path, got {new_path}"
            );
            assert!(!incoming.exists());
            assert_eq!(fs::read(&occupied).unwrap(), b"old-bytes");
            assert_eq!(fs::read(&new_path).unwrap(), b"new-bytes");
        }
        other => panic!("expected Suffix, got {other:?}"),
    }

    let incoming2 = media.join("incoming2.mp4");
    fs::write(&incoming2, b"overwrite-me").expect("write");
    let file2 = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(incoming2.to_str().expect("utf8"), 5, None)
            .expect("incoming2");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant_id))
            .expect("mark2");
        id
    };
    let overwrite =
        resolve_path_collision(&fx.db, &fx.queue, file2, "overwrite", true).expect("overwrite");
    match overwrite {
        ResolvePathCollisionOutcome::Overwrite { file, new_path, .. } => {
            assert_eq!(file.file.status, "ready");
            assert_eq!(Path::new(&new_path), occupied.as_path());
            assert_eq!(fs::read(&occupied).unwrap(), b"overwrite-me");
            assert!(!incoming2.exists());
        }
        other => panic!("expected Overwrite, got {other:?}"),
    }
    let (occupant_status, logs) = {
        let db = fx.db.lock().expect("lock");
        (
            db.get_file_by_id(occupant_id).expect("occupant").status,
            db.list_error_logs(50).expect("logs"),
        )
    };
    assert_eq!(occupant_status, "missing");
    assert!(
        logs.iter().any(|e| {
            e.category == "path_collision"
                && e.message.contains("occupant row overwritten")
                && e.file_id == Some(occupant_id)
        }),
        "expected ErrorLog when occupant overwritten, got {logs:?}"
    );
}

#[test]
fn path_collision_overwrite_never_deletes_the_old_file_itself() {
    let fx = Fixture::new();
    let media = fx.temp().join("to_trash");
    fs::create_dir_all(&media).expect("mkdir");
    let run = |name: &str, bin_works: bool| {
        let occupied = media.join(name);
        let incoming = media.join(format!("incoming-{name}"));
        fs::write(&occupied, b"old-bytes").expect("write occupied");
        fs::write(&incoming, b"new-bytes").expect("write incoming");
        let file_id = {
            let db = fx.db.lock().expect("lock");
            let (id, _) = db
                .upsert_file(incoming.to_str().expect("utf8"), 9, None)
                .expect("incoming");
            db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), None)
                .expect("mark");
            id
        };
        let bin = media.join(format!("bin-{name}"));
        let outcome = resolve_path_collision_with_trash(
            &fx.db,
            &fx.queue,
            file_id,
            "overwrite",
            true,
            |old| {
                // Not while the overwrite can still fail
                let row = fx.db.lock().unwrap().get_file_by_id(file_id).unwrap();
                assert_eq!(row.status, "ready");
                if !bin_works {
                    return Err("no recycle bin here".into());
                }
                fs::rename(old, &bin).map_err(|e| e.to_string())
            },
        )
        .expect("overwrite");
        assert_eq!(fs::read(&occupied).unwrap(), b"new-bytes");
        match outcome {
            ResolvePathCollisionOutcome::Overwrite { kept_old_file, .. } => (kept_old_file, bin),
            other => panic!("expected Overwrite, got {other:?}"),
        }
    };

    let (kept, bin) = run("local.mp4", true);
    assert_eq!(kept, None);
    assert_eq!(fs::read(bin).unwrap(), b"old-bytes");

    let (kept, _) = run("network.mp4", false);
    let kept = kept.expect("must say where the old file is");
    assert_eq!(fs::read(&kept).unwrap(), b"old-bytes");
    let logs = fx.db.lock().unwrap().list_error_logs(50).expect("logs");
    assert!(
        logs.iter().any(|e| e.path.as_deref() == Some(kept.as_str())
            && e.detail.as_deref() == Some("no recycle bin here")),
        "{logs:?}"
    );
}

#[test]
fn path_collision_overwrite_fs_failure_leaves_pending_and_occupant() {
    let fx = Fixture::new();
    let media = fx.temp().join("fsfail");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old-bytes").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");

    let (file_id, occupant_id, occupant_path) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 4, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        let occ_path = db.get_file_by_id(occupant).expect("occ").path;
        (id, occupant, occ_path)
    };

    overwrite_fault::arm_fail_after_backup();
    let err =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect_err("fs fail");
    overwrite_fault::clear();
    assert!(
        err.contains("injected") || err.contains("overwrite"),
        "{err}"
    );

    assert!(occupied.exists());
    assert_eq!(fs::read(&occupied).unwrap(), b"old-bytes");
    assert!(incoming.exists());
    assert_eq!(fs::read(&incoming).unwrap(), b"new-bytes");

    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(mover.status, "path_collision");
    assert!(db.get_pending_path_collision(file_id).unwrap().is_some());
    let occupant = db.get_file_by_id(occupant_id).expect("occupant");
    assert_eq!(occupant.path, occupant_path);
    assert_ne!(occupant.status, "missing");
}

#[test]
fn path_collision_overwrite_restore_failure_writes_error_log() {
    let fx = Fixture::new();
    let media = fx.temp().join("rbfail");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old-bytes").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");

    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 4, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        id
    };

    overwrite_fault::arm_fail_after_backup();
    overwrite_fault::arm_fail_restore();
    let err = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true)
        .expect_err("restore fail");
    overwrite_fault::clear();
    assert!(
        err.contains("restore also failed") || err.contains("idam-bak"),
        "{err}"
    );
    let bak = media.join("Demo.mp4.idam-bak");
    assert!(bak.exists(), "occupant must remain in .idam-bak");
    assert_eq!(fs::read(&bak).unwrap(), b"old-bytes");

    let logs = get_error_logs(&fx.db, Some(20)).expect("logs");
    assert!(
        logs.iter().any(|e| {
            e.category == "path_collision"
                && (e.message.contains("restore also failed")
                    || e.message.contains("idam-bak")
                    || e.detail.as_deref().unwrap_or("").contains("idam-bak"))
        }),
        "expected ErrorLog for restore failure, got {logs:?}"
    );
}

#[test]
fn path_collision_overwrite_db_failure_restores_files() {
    let fx = Fixture::new();
    let media = fx.temp().join("dbfail");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old-bytes").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");

    let (file_id, occupant_id, occupant_path, mover_path) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 4, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        (
            id,
            occupant,
            db.get_file_by_id(occupant).unwrap().path,
            db.get_file_by_id(id).unwrap().path,
        )
    };

    path_collision_tx_fault::arm_fail_commit();
    let err =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect_err("db fail");
    path_collision_tx_fault::clear();
    assert!(err.contains("injected") || err.contains("commit"), "{err}");

    assert!(occupied.exists(), "occupant file restored");
    assert_eq!(fs::read(&occupied).unwrap(), b"old-bytes");
    assert!(incoming.exists(), "source restored");
    assert_eq!(fs::read(&incoming).unwrap(), b"new-bytes");

    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(mover.status, "path_collision");
    assert_eq!(mover.path, mover_path);
    assert!(db.get_pending_path_collision(file_id).unwrap().is_some());
    let occupant = db.get_file_by_id(occupant_id).expect("occupant");
    assert_eq!(occupant.path, occupant_path);
    assert_ne!(occupant.status, "missing");
}

#[test]
fn path_collision_overwrite_requeries_when_occupant_already_moved() {
    let fx = Fixture::new();
    let media = fx.temp().join("stale_occ");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    let moved_away = media.join("elsewhere.mp4");
    fs::write(&occupied, b"orphan-on-disk").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");
    // Keep a real file at the occupant row's new path so reconcile does not mark missing
    fs::write(&moved_away, b"occupant-elsewhere").expect("write elsewhere");

    let (file_id, stale_occupant) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 4, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        // Occupant row moved away; disk file at desired is now untracked
        db.update_file_path(occupant, moved_away.to_str().expect("utf8"))
            .expect("move occupant path");
        (id, occupant)
    };

    let overwrite =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("overwrite");
    match overwrite {
        ResolvePathCollisionOutcome::Overwrite { file, new_path, .. } => {
            assert_eq!(file.file.status, "ready");
            assert_eq!(Path::new(&new_path), occupied.as_path());
            assert_eq!(fs::read(&occupied).unwrap(), b"new-bytes");
        }
        other => panic!("expected Overwrite, got {other:?}"),
    }
    let stale = {
        let db = fx.db.lock().expect("lock");
        db.get_file_by_id(stale_occupant).expect("stale")
    };
    assert_eq!(stale.path, moved_away.to_string_lossy());
    assert_ne!(
        stale.status, "missing",
        "stale occupant must not be marked missing"
    );
}

#[test]
fn path_collision_overwrite_refuses_a_file_the_user_was_not_shown() {
    let fx = Fixture::new();
    let media = fx.temp().join("other_occ");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    let moved_away = media.join("elsewhere.mp4");
    fs::write(&incoming, b"new-bytes").expect("write incoming");
    fs::write(&moved_away, b"shown").expect("write shown");

    let (file_id, newcomer) = {
        let db = fx.db.lock().expect("lock");
        let (shown, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 5, None)
            .expect("shown");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 9, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(shown))
            .expect("mark");
        // The shown file moved away and another one was organized to the same place
        db.update_file_path(shown, moved_away.to_str().expect("utf8"))
            .expect("move shown");
        fs::write(&occupied, b"newcomer").expect("write newcomer");
        let (newcomer, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 8, None)
            .expect("newcomer");
        (id, newcomer)
    };

    let err = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true)
        .expect_err("must refuse");
    assert!(err.contains(&format!("#{newcomer}")), "{err}");
    assert_eq!(fs::read(&occupied).unwrap(), b"newcomer");
    assert_eq!(fs::read(&incoming).unwrap(), b"new-bytes");

    // The user has now been told which file it is
    resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("overwrite");
    assert_eq!(fs::read(&occupied).unwrap(), b"new-bytes");
}

#[test]
fn path_collision_overwrite_via_copy_helper_roundtrip() {
    // Unit-level cross-volume path exercised through public test helper
    let dir = tempfile::tempdir().expect("temp");
    let src = dir.path().join("new.mp4");
    let dest = dir.path().join("old.mp4");
    fs::write(&src, b"new-bytes").expect("src");
    fs::write(&dest, b"old-bytes").expect("dest");
    let outcome = move_file_overwrite_via_copy(&src, &dest).expect("copy ovw");
    assert!(!outcome.case_only);
    assert!(!src.exists());
    assert_eq!(fs::read(&dest).unwrap(), b"new-bytes");
}

#[test]
fn path_collision_overwrite_crash_before_commit_recovers_on_restart() {
    // #59 N4 / B1: FS overwrite done, DB not committed → restart finishes commit
    // and keeps `.idam-bak` for manual cleanup
    let fx = Fixture::new();
    let media = fx.temp().join("n4_crash");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old-bytes").expect("write occupied");
    fs::write(&incoming, b"new-bytes").expect("write incoming");

    let (file_id, occupant_id, mover_path) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 9, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 9, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        (id, occupant, db.get_file_by_id(id).unwrap().path)
    };

    // Simulate crash after FS success / before commit: mover at dest, occupant in bak
    let bak = media.join("Demo.mp4.idam-bak");
    fs::rename(&occupied, &bak).expect("bak");
    fs::rename(&incoming, &occupied).expect("mover to dest");
    fs::write(media.join("incoming.srt"), "text").expect("subtitle");
    {
        let db = fx.db.lock().expect("lock");
        let dest_id = read_fs_file_id(&occupied).unwrap().expect("dest id");
        db.set_pending_move_to(file_id, occupied.to_str().expect("utf8"), Some(dest_id))
            .expect("pending");
    }
    assert!(!Path::new(&mover_path).exists());
    assert_eq!(fs::read(&occupied).unwrap(), b"new-bytes");
    assert!(bak.exists());

    let outcome =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("recover");
    match outcome {
        ResolvePathCollisionOutcome::Overwrite { file, new_path, kept_old_file } => {
            assert!(kept_old_file.is_some_and(|p| p.ends_with("Demo.mp4.idam-bak")));
            assert_eq!(file.file.status, "ready");
            assert_eq!(Path::new(&new_path), occupied.as_path());
            assert_eq!(fs::read(&occupied).unwrap(), b"new-bytes");
        }
        other => panic!("expected Overwrite recovery, got {other:?}"),
    }
    assert!(bak.exists(), "bak must be kept for manual cleanup (B1)");
    assert_eq!(fs::read(&bak).unwrap(), b"old-bytes");
    assert!(media.join("Demo.srt").exists(), "subtitle must follow the video");
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(Path::new(&mover.path), occupied.as_path());
    let occupant = db.get_file_by_id(occupant_id).expect("occupant");
    assert_eq!(occupant.status, "missing");
    assert!(occupant.path.contains("#displaced-"));
    assert!(
        db.list_error_logs(20).unwrap().iter().any(|e| {
            e.category == "path_collision"
                && e.message.contains("completed overwrite after crash")
                && e.detail
                    .as_deref()
                    .unwrap_or("")
                    .contains("Demo.mp4.idam-bak")
        }),
        "recovery should log bak path for cleanup"
    );
}

fn setup_crashed_overwrite(
    fx: &Fixture,
    media_name: &str,
    mover_bytes: &[u8],
    bak_bytes: &[u8],
    mover_phash: Option<&str>,
) -> (i64, std::path::PathBuf, std::path::PathBuf, String) {
    let media = fx.temp().join(media_name);
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, bak_bytes).expect("occupied");
    fs::write(&incoming, mover_bytes).expect("incoming");
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(
                occupied.to_str().expect("utf8"),
                bak_bytes.len() as u64,
                None,
            )
            .expect("occupant");
        let (id, _) = db
            .upsert_file(
                incoming.to_str().expect("utf8"),
                mover_bytes.len() as u64,
                mover_phash.map(|s| s.to_string()),
            )
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        id
    };
    let bak = media.join("Demo.mp4.idam-bak");
    fs::rename(&occupied, &bak).expect("bak");
    fs::rename(&incoming, &occupied).expect("mover to dest");
    let mover_path = {
        let db = fx.db.lock().expect("lock");
        // #66: overwrite flow writes pending before FS; crash mid-commit leaves it set
        let dest_id = read_fs_file_id(&occupied).unwrap().expect("dest id");
        db.set_pending_move_to(file_id, occupied.to_str().expect("utf8"), Some(dest_id))
            .expect("pending");
        db.get_file_by_id(file_id).unwrap().path
    };
    (file_id, occupied, bak, mover_path)
}

#[test]
fn path_collision_overwrite_crash_defers_when_source_parent_unreachable() {
    // S-A: offline volume → retryable; mover stays path_collision; bak kept
    let fx = Fixture::new();
    let (file_id, _occupied, bak, _mover_path) =
        setup_crashed_overwrite(&fx, "n4_offline", b"new-bytes", b"old-bytes", None);
    // #61: update_file_path stores normalize_db_path (Windows / → \)
    let offline_path = "/idam-offline-vol-xyz/media/incoming.mp4";
    let stored_path = {
        let db = fx.db.lock().expect("lock");
        db.update_file_path(file_id, offline_path)
            .expect("point mover at offline parent");
        db.get_file_by_id(file_id).expect("mover").path
    };
    let err =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect_err("offline");
    assert!(
        err.to_lowercase().contains("retryable") || err.to_lowercase().contains("unreachable"),
        "expected retryable offline error got {err}"
    );
    assert!(bak.exists(), "bak kept while offline");
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(mover.status, "path_collision");
    assert_eq!(mover.path, stored_path);
}

#[test]
fn path_collision_overwrite_crash_recovers_without_bak_when_identity_matches() {
    // N1: bak already gone but dest matches mover → complete commit (like #60 heal)
    let fx = Fixture::new();
    let (file_id, occupied, bak, _mover_path) =
        setup_crashed_overwrite(&fx, "n4_no_bak", b"new-bytes", b"old-bytes", None);
    fs::remove_file(&bak).expect("drop bak");
    let outcome =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("recover");
    match outcome {
        ResolvePathCollisionOutcome::Overwrite { file, new_path, .. } => {
            assert_eq!(file.file.status, "ready");
            assert_eq!(Path::new(&new_path), occupied.as_path());
        }
        other => panic!("expected Overwrite got {other:?}"),
    }
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(Path::new(&mover.path), occupied.as_path());
    assert_ne!(mover.status, "missing");
}

#[test]
fn path_collision_overwrite_crash_refuses_size_mismatch_keeps_bak() {
    let fx = Fixture::new();
    let (file_id, occupied, bak, mover_path) =
        setup_crashed_overwrite(&fx, "n4_size", b"new-bytes", b"old-bytes", None);
    // No pending → size/phash backup path must still refuse a mismatched dest
    {
        let db = fx.db.lock().expect("lock");
        db.clear_pending_move_to(file_id).expect("clear pending");
    }
    // Dest no longer matches DB size recorded for the mover
    fs::write(&occupied, b"different-longer-payload").expect("resize dest");
    let err = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true)
        .expect_err("size mismatch");
    assert!(
        err.to_lowercase().contains("does not match") || err.to_lowercase().contains("refused"),
        "{err}"
    );
    assert!(bak.exists(), "bak kept");
    assert!(occupied.exists(), "dest kept");
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(
        mover.status, "path_collision",
        "mover must not be marked missing"
    );
    assert_eq!(mover.path, mover_path);
    assert!(
        db.list_error_logs(20)
            .unwrap()
            .iter()
            .any(|e| { e.category == "path_collision" && e.message.contains("does not match") }),
        "ErrorLog on size mismatch"
    );
}

#[test]
fn path_collision_overwrite_crash_refuses_phash_mismatch_keeps_bak() {
    let fx = Fixture::new();
    let (file_id, occupied, bak, mover_path) = setup_crashed_overwrite(
        &fx,
        "n4_phash",
        b"new-bytes",
        b"old-bytes",
        Some("0123456789abcdef"),
    );
    {
        let db = fx.db.lock().expect("lock");
        db.clear_pending_move_to(file_id).expect("clear pending");
    }
    heal_identity_override::arm_dest_phash("fedcba9876543210");
    let err = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true)
        .expect_err("phash mismatch");
    heal_identity_override::clear();
    assert!(
        err.to_lowercase().contains("does not match") || err.to_lowercase().contains("refused"),
        "{err}"
    );
    assert!(bak.exists(), "bak kept");
    assert!(occupied.exists(), "dest kept");
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(mover.status, "path_collision");
    assert_eq!(mover.path, mover_path);
    assert!(
        db.list_error_logs(20)
            .unwrap()
            .iter()
            .any(|e| { e.category == "path_collision" && e.message.contains("does not match") }),
        "ErrorLog on phash mismatch"
    );
}

#[test]
fn path_collision_overwrite_crash_refuses_multiple_baks_keeps_them() {
    let fx = Fixture::new();
    let (file_id, occupied, bak, mover_path) =
        setup_crashed_overwrite(&fx, "n4_multi_bak", b"new-bytes", b"old-bytes", None);
    let bak2 = occupied.parent().unwrap().join("Demo.mp4.idam-bak-2");
    fs::write(&bak2, b"other-old").expect("bak2");
    let err = resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true)
        .expect_err("ambiguous bak");
    assert!(
        err.to_lowercase().contains("multiple") || err.to_lowercase().contains("refused"),
        "{err}"
    );
    assert!(bak.exists(), "primary bak kept");
    assert!(bak2.exists(), "numbered bak kept");
    assert!(occupied.exists());
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(mover.status, "path_collision");
    assert_eq!(mover.path, mover_path);
    assert!(
        db.list_error_logs(20)
            .unwrap()
            .iter()
            .any(|e| { e.category == "path_collision" && e.message.contains("multiple idam-bak") }),
        "ErrorLog on ambiguous bak"
    );
}

#[test]
fn path_collision_suffix_avoids_db_owned_path() {
    // #59: suffix must skip candidates that exist only as Files.path rows
    let fx = Fixture::new();
    let media = fx.temp().join("suffix_db");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    let db_taken = media.join("Demo_2.mp4");
    fs::write(&occupied, b"old").expect("occupied");
    fs::write(&incoming, b"new").expect("incoming");
    // Demo_2 exists only in DB (no file on disk)
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (_ghost, _) = db
            .upsert_file(db_taken.to_str().expect("utf8"), 1, None)
            .expect("ghost");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 3, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        id
    };
    let suffix =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "suffix", false).expect("suffix");
    match suffix {
        ResolvePathCollisionOutcome::Suffix { new_path, .. } => {
            assert!(
                new_path.contains("Demo_3"),
                "expected Demo_3 after DB-owned Demo_2, got {new_path}"
            );
            assert!(Path::new(&new_path).exists());
            assert!(!db_taken.exists(), "must not clobber DB-only path on disk");
        }
        other => panic!("expected Suffix, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn path_collision_overwrite_hardlink_occupant_displaced_missing() {
    // #59 S1: same-inode overwrite displaces + marks missing (keeps Metadata/Tags)
    // Nit: on Linux rename of a hard link may leave the original path present
    let fx = Fixture::new();
    let media = fx.temp().join("hardlink_occ");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&incoming, b"same-bytes").expect("write");
    fs::hard_link(&incoming, &occupied).expect("hardlink");

    let (file_id, occupant_id) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 10, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 10, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        (id, occupant)
    };

    assert!(
        is_same_file_identity(&incoming, &occupied),
        "precondition: hardlink identity"
    );
    let outcome =
        resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("ovw");
    match outcome {
        ResolvePathCollisionOutcome::Overwrite { file, .. } => {
            assert_eq!(file.file.status, "ready");
        }
        other => panic!("expected Overwrite, got {other:?}"),
    }
    let db = fx.db.lock().expect("lock");
    let occupant = db.get_file_by_id(occupant_id).expect("occupant kept");
    assert_eq!(occupant.status, "missing");
    assert!(occupant.path.contains("#displaced-"));
    assert!(
        db.list_error_logs(20).unwrap().iter().any(|e| {
            e.category == "path_collision"
                && e.message.contains("same-file")
                && e.file_id == Some(occupant_id)
        }),
        "expected same-file overwrite ErrorLog"
    );
}

#[test]
fn overwrite_clears_pending_move_to_after_commit() {
    let fx = Fixture::new();
    let media = fx.temp().join("pending_clear");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    fs::write(&occupied, b"old").expect("occupied");
    fs::write(&incoming, b"new").expect("incoming");
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), 3, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), 3, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        id
    };
    resolve_path_collision(&fx.db, &fx.queue, file_id, "overwrite", true).expect("overwrite");
    let db = fx.db.lock().expect("lock");
    assert_eq!(db.get_pending_move_to(file_id).unwrap(), None);
    assert_eq!(
        Path::new(&db.get_file_by_id(file_id).unwrap().path),
        occupied.as_path()
    );
}

#[test]
fn startup_recover_pending_overwrite_without_bak_uses_pending() {
    // Exact-duplicate bytes at dest, no bak: pending_move_to is what makes recovery safe
    let fx = Fixture::new();
    let media = fx.temp().join("pending_exact_dup");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    let same = b"identical-payload";
    fs::write(&occupied, same).expect("occupied");
    fs::write(&incoming, same).expect("incoming");
    let (file_id, occupant_id) = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), same.len() as u64, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), same.len() as u64, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        (id, occupant)
    };
    // Crash after FS overwrite, bak already gone, pending set
    let bak = media.join("Demo.mp4.idam-bak");
    fs::rename(&occupied, &bak).expect("bak");
    fs::rename(&incoming, &occupied).expect("mover to dest");
    fs::remove_file(&bak).expect("drop bak");
    {
        let db = fx.db.lock().expect("lock");
        let dest_id = read_fs_file_id(&occupied).unwrap().expect("dest id");
        db.set_pending_move_to(file_id, occupied.to_str().expect("utf8"), Some(dest_id))
            .expect("pending");
    }
    let n = recover_pending_moves(&fx.db).expect("startup recover");
    assert_eq!(n, 1);
    let db = fx.db.lock().expect("lock");
    let mover = db.get_file_by_id(file_id).expect("mover");
    assert_eq!(Path::new(&mover.path), occupied.as_path());
    assert_eq!(db.get_pending_move_to(file_id).unwrap(), None);
    let occupant = db.get_file_by_id(occupant_id).expect("occupant");
    assert_eq!(occupant.status, "missing");
    assert!(occupant.path.contains("#displaced-"));
}

#[test]
fn startup_recover_refuses_exact_duplicate_different_fs_id() {
    // S3: same bytes at dest but different inode; size/phash would match — must refuse
    let fx = Fixture::new();
    let media = fx.temp().join("pending_refuse_dup");
    fs::create_dir_all(&media).expect("mkdir");
    let occupied = media.join("Demo.mp4");
    let incoming = media.join("incoming.mp4");
    let same = b"identical-payload";
    fs::write(&occupied, same).expect("occupied");
    fs::write(&incoming, same).expect("incoming");
    let src_id = read_fs_file_id(&incoming).unwrap().expect("src id");
    let dest_id = read_fs_file_id(&occupied).unwrap().expect("dest id");
    assert_ne!(src_id, dest_id);
    let file_id = {
        let db = fx.db.lock().expect("lock");
        let (occupant, _) = db
            .upsert_file(occupied.to_str().expect("utf8"), same.len() as u64, None)
            .expect("occupant");
        let (id, _) = db
            .upsert_file(incoming.to_str().expect("utf8"), same.len() as u64, None)
            .expect("incoming");
        db.mark_path_collision_atomic(id, occupied.to_str().expect("utf8"), Some(occupant))
            .expect("mark");
        id
    };
    fs::remove_file(&incoming).expect("drop source without moving");
    {
        let db = fx.db.lock().expect("lock");
        db.set_pending_move_to(file_id, occupied.to_str().expect("utf8"), Some(src_id))
            .expect("pending");
    }
    let n = recover_pending_moves(&fx.db).expect("recover");
    assert_eq!(n, 0, "must not commit onto a different file");
    let db = fx.db.lock().expect("lock");
    assert!(db.get_pending_move_to(file_id).unwrap().is_some());
    assert_eq!(db.get_file_by_id(file_id).unwrap().status, "path_collision");
    assert!(
        db.list_error_logs(20)
            .unwrap()
            .iter()
            .any(|e| e.message.contains("fs id")),
        "ErrorLog on fs id mismatch"
    );
}

#[test]
fn missing_reconcile_check_cleanup_and_reattach_roundtrip() {
    let fx = Fixture::new();
    let app_data = fx.temp();
    missing_reconcile_test_hooks::set(Some(Duration::from_secs(0)));
    let covers = app_data.join("covers");
    fs::create_dir_all(&covers).expect("covers");
    let orphan = covers.join("cover_orphan.jpg");
    fs::write(&orphan, b"orphan").expect("orphan");

    let rated = app_data.join("rated.mp4");
    let empty = app_data.join("empty.mp4");
    fs::write(&rated, b"rated-bytes").expect("rated");
    fs::write(&empty, b"empty-bytes").expect("empty");

    let (rated_id, empty_id) = {
        let db = fx.db.lock().expect("lock");
        let (rated_id, _) = db
            .upsert_file(
                rated.to_str().unwrap(),
                11,
                Some("aabbccdd11223344".into()),
            )
            .expect("insert rated");
        db.set_file_rating(rated_id, Some(5)).expect("rating");
        let (empty_id, _) = db
            .upsert_file(empty.to_str().unwrap(), 11, None)
            .expect("insert empty");
        (rated_id, empty_id)
    };
    fs::remove_file(&rated).expect("rm rated");
    fs::remove_file(&empty).expect("rm empty");

    {
        let db = fx.db.lock().expect("lock");
        let report = check_missing_files(&db, app_data).expect("check");
        assert_eq!(report.summary.missing_with_personal_data_count, 1);
        assert_eq!(report.summary.missing_without_personal_data_count, 1);
        assert!(report.summary.orphan_cache_count >= 1);
        assert_eq!(db.get_file_by_id(rated_id).unwrap().status, "ready");
    }

    {
        let db = fx.db.lock().expect("lock");
        let result = cleanup_missing_files(
            &db,
            app_data,
            &MissingCleanupOptions {
                delete_orphan_cache: true,
                delete_rows_without_personal_data: true,
            },
        )
        .expect("cleanup");
        assert_eq!(result.deleted_row_count, 1);
        assert!(result.marked_missing_count >= 1);
        assert!(result.deleted_orphan_cache_count >= 1);
        assert!(!orphan.exists());
        assert!(db.get_file_by_id(empty_id).is_err());
        let kept = db.get_file_by_id(rated_id).unwrap();
        assert_eq!(kept.status, "missing");
        assert_eq!(kept.rating, Some(5));
    }

    let moved = app_data.join("library").join("moved.mp4");
    fs::create_dir_all(moved.parent().unwrap()).expect("mkdir");
    fs::write(&moved, b"rated-bytes").expect("moved");
    {
        let db = fx.db.lock().expect("lock");
        let (new, _) = db
            .upsert_file(moved.to_str().unwrap(), 11, Some("aabbccdd11223344".into()))
            .expect("insert moved");
        let kept = db.absorb_provisional_into_missing(new).expect("absorb");
        assert_eq!(kept, Some(rated_id));
        let row = db.get_file_by_id(rated_id).unwrap();
        assert_eq!(row.status, "ready");
        assert_eq!(row.rating, Some(5));
    }
    missing_reconcile_test_hooks::clear();
}

#[test]
fn write_phashes_reattaches_moved_missing_before_exact_dedup() {
    // #74 B2: full write_phashes path must absorb into missing, not PathSuppress
    let fx = Fixture::new();
    let app_data = fx.temp();
    let old = app_data.join("original.mp4");
    fs::write(&old, b"identical-bytes").expect("old");
    let missing_id = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(
                old.to_str().unwrap(),
                15,
                Some("0123456789abcdef".into()),
            )
            .expect("insert");
        db.set_file_rating(id, Some(5)).expect("rating");
        db.update_file_status(id, "missing").expect("missing");
        id
    };
    fs::remove_file(&old).expect("rm old");

    let moved = app_data.join("elsewhere").join("copy.mp4");
    fs::create_dir_all(moved.parent().unwrap()).expect("mkdir");
    fs::write(&moved, b"identical-bytes").expect("moved");
    let provisional_id = {
        let db = fx.db.lock().expect("lock");
        let (id, _) = db
            .upsert_file(moved.to_str().unwrap(), 15, None)
            .expect("provisional");
        db.update_file_status(id, "processing").expect("processing");
        id
    };

    {
        let db = fx.db.lock().expect("lock");
        let outcomes = write_phashes(
            &db,
            &[(provisional_id, Some("0123456789abcdef".into()))],
            None,
            4,
        )
        .expect("write_phashes");
        assert_eq!(outcomes.len(), 1);
        assert!(
            db.get_file_by_id(provisional_id).is_err(),
            "provisional must be absorbed"
        );
        let row = db.get_file_by_id(missing_id).expect("missing survivor");
        assert_eq!(row.status, "ready");
        assert_eq!(row.rating, Some(5));
        assert!(
            row.path.contains("copy.mp4"),
            "path updated to moved location: {}",
            row.path
        );
    }
}
