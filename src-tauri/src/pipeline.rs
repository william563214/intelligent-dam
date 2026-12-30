//! Automatic post-ingest pipeline: scrape → template move → preview
//!
//! Runs after Watcher registers a file Step failures are isolated so the
//! watcher worker keeps running Status follows #19 rules (scrape_failed
//! preserved across transient preview work)

use crate::database::{Database, FileRecord, Metadata};
use crate::disk_space::{self, disk_space_error_category};
use crate::ffmpeg;
use crate::file_status;
use crate::folder_tags;
use crate::moving::{self, Work};
use crate::path_suppression::PathSuppression;
use crate::path_template::{
    self, destination_collides, move_file, render_output_path, rollback_move, TemplateContext,
};
use crate::scraper::{
    avdc_work_dir, no_source_set_up, scrape_metadata, to_scrape_merge_input, ScrapeFailed,
    ScrapeRunResult,
};
use crate::settings::{AppSettings, MediaGenOptions, SettingsStore};
use crate::studio_fold::{path_ends_with_folded, studio_segment_compare_key, StudioNames};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

#[allow(non_upper_case_globals)]
const pipeline_event_name: &str = "watcher-pipeline-progress";

#[allow(non_upper_case_globals)]
const env_disable: &str = "IDAM_PIPELINE_DISABLE";

#[allow(non_upper_case_globals)]
const env_skip_scrape: &str = "IDAM_PIPELINE_SKIP_SCRAPE";

#[allow(non_upper_case_globals)]
const env_skip_move: &str = "IDAM_PIPELINE_SKIP_MOVE";

#[allow(non_upper_case_globals)]
const env_skip_preview: &str = "IDAM_PIPELINE_SKIP_PREVIEW";

/// Toggle individual steps (env overrides applied via [`PipelineOptions::from_env`])
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineOptions {
    pub enable_scrape: bool,
    pub enable_move: bool,
    pub enable_preview: bool,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            enable_scrape: true,
            enable_move: true,
            enable_preview: true,
        }
    }
}

impl PipelineOptions {
    /// Read skip flags from the environment for testing
    pub fn from_env() -> Self {
        let mut opts = Self::default();
        if env_flag_truthy(env_disable) {
            opts.enable_scrape = false;
            opts.enable_move = false;
            opts.enable_preview = false;
            return opts;
        }
        if env_flag_truthy(env_skip_scrape) {
            opts.enable_scrape = false;
        }
        if env_flag_truthy(env_skip_move) {
            opts.enable_move = false;
        }
        if env_flag_truthy(env_skip_preview) {
            opts.enable_preview = false;
        }
        opts
    }

    /// Every step `other` does is also done by this
    pub(crate) fn covers(&self, other: &Self) -> bool {
        self.enable_scrape >= other.enable_scrape
            && self.enable_move >= other.enable_move
            && self.enable_preview >= other.enable_preview
    }

    pub fn is_noop(&self) -> bool {
        !self.enable_scrape && !self.enable_move && !self.enable_preview
    }
}

fn env_flag_truthy(name: &str) -> bool {
    match std::env::var(name) {
        Ok(v) => {
            let t = v.trim().to_ascii_lowercase();
            t == "1" || t == "true" || t == "yes" || t == "on"
        }
        Err(_) => false,
    }
}

/// Payload emitted for UI progress observation
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineProgressEvent {
    pub file_id: i64,
    pub path: String,
    pub step: String,
    pub status: String,
    pub message: Option<String>,
    pub new_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PipelineResult {
    pub scrape_ok: Option<bool>,
    pub moved_to: Option<PathBuf>,
    pub preview_path: Option<String>,
    pub final_status: String,
    pub errors: Vec<String>,
    /// The one of `errors` that came from scraping
    pub scrape_error: Option<String>,
    pub aborted: bool,
}

fn stopped(stop_flag: Option<&AtomicBool>) -> bool {
    stop_flag.map(|f| f.load(Ordering::SeqCst)).unwrap_or(false)
}

fn persist_step_error(
    db: &Arc<Mutex<Database>>,
    category: &str,
    file_id: i64,
    path: &str,
    message: &str,
) {
    persist_step_error_with_level(db, category, file_id, path, message, "error");
}

fn persist_step_error_with_level(
    db: &Arc<Mutex<Database>>,
    category: &str,
    file_id: i64,
    path: &str,
    message: &str,
    level: &str,
) {
    if let Ok(guard) = db.lock() {
        if let Err(e) = guard.insert_error_log_with_level(
            category,
            Some(file_id),
            if path.is_empty() { None } else { Some(path) },
            message,
            None,
            level,
        ) {
            eprintln!("pipeline: failed to write ErrorLog: {}", e);
        }
    }
}

/// True when scrape already ran (success with source_type scrape_failed or parked multi-match)
/// Used to skip re-scrape when a move lands back under the watch tree
pub fn is_already_scraped(db: &Database, file_id: i64) -> Result<bool> {
    let file = db.get_file_by_id(file_id)?;
    Ok(file.status == file_status::scrape_failed || has_scrape_result(db, file_id)?)
}

/// A match, or several the user has to choose from
fn has_scrape_result(db: &Database, file_id: i64) -> Result<bool> {
    // Parked ThePornDB multi-match awaiting manual pick (#134) — do not auto re-scrape
    if db.has_scrape_choice_pending(file_id)? {
        return Ok(true);
    }
    has_scraped_metadata(db, file_id)
}

fn has_scraped_metadata(db: &Database, file_id: i64) -> Result<bool> {
    let meta = db.get_metadata(file_id)?;
    Ok(meta
        .and_then(|m| m.source_type)
        .is_some_and(|s| !s.trim().is_empty()))
}

fn has_sprite(db: &Database, file_id: i64) -> Result<bool> {
    Ok(db
        .get_metadata(file_id)?
        .and_then(|m| m.sprite_sheet_path)
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false))
}

/// Nothing scraped or entered yet: organizing would only file it under `Unknown/undated_…`
pub fn lacks_organize_metadata(meta: Option<&Metadata>) -> bool {
    let blank = |v: &Option<String>| v.as_deref().is_none_or(|s| s.trim().is_empty());
    meta.is_none_or(|m| {
        blank(&m.title) && blank(&m.studio) && blank(&m.release_date)
    })
}

fn is_rootless(settings: &AppSettings) -> bool {
    settings.organize_output_root.trim().is_empty()
        && !path_template::is_absolute_template(settings.output_template.trim())
}

/// Where the template puts this file. Without an output root the folders are made next to
/// the file, so one that is already inside them only gets its new name.
pub fn template_destination(
    settings: &AppSettings,
    ctx: &TemplateContext,
    source: &Path,
    base_dir: &Path,
) -> Result<PathBuf> {
    let template = settings.output_template.trim();
    if is_rootless(settings) {
        let relative = render_output_path(template, ctx, Path::new(""))?;
        if let (Some(folders), Some(name), Some(current)) =
            (relative.parent(), relative.file_name(), source.parent())
        {
            if path_ends_with_folded(current, folders) {
                return Ok(current.join(name));
            }
        }
    }
    render_output_path(template, ctx, base_dir)
}

/// `T_2.mp4` can stand for `T.mp4`, if the user chose the numbered name over a collision
fn is_numbered_name(source: &Path, desired: &Path) -> bool {
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned());
    let (Some(folder), Some(name), Some(plain)) = (source.parent(), stem(source), stem(desired))
    else {
        return false;
    };
    let numbered = name
        .strip_prefix(&plain)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    numbered && desired.parent().is_some_and(|d| path_template::paths_equal(folder, d))
}

fn chose_numbered_name(db: &Mutex<Database>, file_id: i64, desired: &Path) -> Result<bool> {
    Ok(db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?
        .has_resolved_path_collision(file_id, &desired.to_string_lossy(), "suffix")?)
}

/// True when template render already equals the file's current path (move no-op)
///
/// Absolute templates compare full paths Relative templates also treat a path
/// that already ends with the rendered `studio/title.ext` layout as organized
/// so soft re-enqueue does not nest another studio folder.
/// Asks the disk without the database lock.
pub fn destination_equals_source(
    db: &Mutex<Database>,
    file_id: i64,
    settings: &AppSettings,
    names: &mut StudioNames,
) -> Result<bool> {
    let facts = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        MoveFacts::load(&guard, file_id, names)?
    };
    is_at_destination(&facts, settings, names, |desired| chose_numbered_name(db, file_id, desired))
}

/// What the library knows that decides where a file goes. Read under the database lock,
/// so the disk can be asked after letting go of it
struct MoveFacts {
    path: String,
    meta: Option<Metadata>,
    first_actor: Option<String>,
}

impl MoveFacts {
    fn load(db: &Database, file_id: i64, names: &mut StudioNames) -> Result<Self> {
        names.library(|| db.studio_canonical_map().unwrap_or_default());
        let tags = db.get_file_tags(file_id).unwrap_or_default();
        Ok(Self {
            path: db.get_file_by_id(file_id)?.path,
            meta: db.get_metadata(file_id)?,
            first_actor: tags
                .into_iter()
                .find(|t| t.category.as_deref() == Some("Actor"))
                .map(|t| t.name),
        })
    }
}

/// `chose_numbered` tells whether the user picked a numbered name when this one was taken
fn is_at_destination(
    facts: &MoveFacts,
    settings: &AppSettings,
    names: &mut StudioNames,
    chose_numbered: impl FnOnce(&Path) -> Result<bool>,
) -> Result<bool> {
    let template = settings.output_template.trim();
    if template.is_empty() {
        return Ok(false);
    }

    let source = PathBuf::from(&facts.path);
    crate::file_open::asking_disk();
    if !source.is_file() {
        return Ok(false);
    }

    let meta = &facts.meta;
    let first_actor = facts.first_actor.as_deref();
    let base_dir = settings.organize_base_dir_for(&source);
    // #128 same studio folder folding as batch organize preview/execute
    let studio_resolved = names.resolve(
        meta.as_ref().and_then(|m| m.studio.as_deref()),
        &base_dir,
    );
    let ctx = TemplateContext::from_metadata(
        &source,
        studio_resolved.as_deref(),
        meta.as_ref().and_then(|m| m.release_date.as_deref()),
        meta.as_ref().and_then(|m| m.title.as_deref()),
        first_actor,
        &settings.number_rules,
    );
    let desired = template_destination(settings, &ctx, &source, &base_dir)?;
    if path_template::paths_equal(&source, &desired)
        || (is_numbered_name(&source, &desired) && chose_numbered(&desired)?)
    {
        return Ok(true);
    }
    let rootless = is_rootless(settings);
    if !lacks_organize_metadata(meta.as_ref())
        && path_template::is_in_template_layout(
            template,
            &source,
            (!rootless).then_some(base_dir.as_path()),
            studio_resolved.as_deref(),
            meta.as_ref().and_then(|m| m.release_date.as_deref()),
            meta.as_ref().and_then(|m| m.title.as_deref()),
            first_actor,
            &settings.number_rules,
        )?
    {
        return Ok(true);
    }

    // Relative template: file may already sit at .../<rendered relative>
    // after a prior organize; re-render from parent would nest another level
    // When organize_output_root is set skip this ends_with heuristic — leftover
    // files under the old source-parent layout must still move (#124 / #126 B1)
    if rootless {
        let relative = render_output_path(template, &ctx, Path::new(""))?;
        if !relative.as_os_str().is_empty()
            && (source.ends_with(&relative) || path_ends_with_folded(&source, &relative))
        {
            return Ok(true);
        }
        // #128 B1: minority casing already on disk — also render with the file's
        // own studio spelling so ends_with / fold match before nesting another folder
        let raw_studio = meta.as_ref().and_then(|m| m.studio.as_deref());
        if let Some(raw) = raw_studio.map(str::trim).filter(|s| !s.is_empty()) {
            let same_key = studio_resolved
                .as_deref()
                .map(|r| studio_segment_compare_key(r) == studio_segment_compare_key(raw))
                .unwrap_or(false);
            let spelling_differs = studio_resolved.as_deref() != Some(raw);
            if same_key && spelling_differs {
                let ctx_raw = TemplateContext::from_metadata(
                    &source,
                    Some(raw),
                    meta.as_ref().and_then(|m| m.release_date.as_deref()),
                    meta.as_ref().and_then(|m| m.title.as_deref()),
                    first_actor,
                    &settings.number_rules,
                );
                let relative_raw = render_output_path(template, &ctx_raw, Path::new(""))?;
                if !relative_raw.as_os_str().is_empty()
                    && (source.ends_with(&relative_raw)
                        || path_ends_with_folded(&source, &relative_raw))
                {
                    return Ok(true);
                }
            }
        }
    }

    Ok(false)
}

/// Soften options for a file that is already organized under the watch tree
///
/// When `settings` is provided also disables move if the template destination
/// already equals the current path so fully-done files become noop
pub fn options_for_existing_file(
    db: &Database,
    file_id: i64,
    base: &PipelineOptions,
    settings: Option<&AppSettings>,
) -> Result<PipelineOptions> {
    let mut names = StudioNames::default();
    let (mut opts, facts) = soften_options(db, file_id, base, settings, false, &mut names)?;
    if let (Some(facts), Some(settings)) = (facts, settings) {
        let chose_numbered = |desired: &Path| {
            Ok(db.has_resolved_path_collision(file_id, &desired.to_string_lossy(), "suffix")?)
        };
        opts.enable_move = !stays_put(&facts, settings, &mut names, chose_numbered)?;
    }
    Ok(opts)
}

/// [`options_for_existing_file`] for callers without the database lock: a slow or missing
/// drive then holds up this file only. Pass the same `names` for a whole batch.
///
/// `retry_failed` scrapes again after a failed scrape; only for what the user asked for
pub fn options_without_lock(
    db: &Mutex<Database>,
    file_id: i64,
    base: &PipelineOptions,
    settings: &AppSettings,
    retry_failed: bool,
    names: &mut StudioNames,
) -> Result<PipelineOptions> {
    let lock = || {
        db.lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))
    };
    let (mut opts, facts) =
        soften_options(&*lock()?, file_id, base, Some(settings), retry_failed, names)?;
    if let Some(facts) = facts {
        let chose_numbered = |desired: &Path| chose_numbered_name(db, file_id, desired);
        opts.enable_move = !stays_put(&facts, settings, names, chose_numbered)?;
    }
    Ok(opts)
}

/// Excluded paths never organize via pipeline / manual enqueue (#126 S2)
fn stays_put(
    facts: &MoveFacts,
    settings: &AppSettings,
    names: &mut StudioNames,
    chose_numbered: impl FnOnce(&Path) -> Result<bool>,
) -> Result<bool> {
    crate::file_open::asking_disk();
    Ok(settings.is_organize_path_excluded(&facts.path)
        || is_at_destination(facts, settings, names, chose_numbered)?)
}

/// The part the library alone decides. Facts come back when a move is still wanted
fn soften_options(
    db: &Database,
    file_id: i64,
    base: &PipelineOptions,
    settings: Option<&AppSettings>,
    retry_failed: bool,
    names: &mut StudioNames,
) -> Result<(PipelineOptions, Option<MoveFacts>)> {
    let mut opts = base.clone();
    let settled = if retry_failed {
        has_scrape_result(db, file_id)?
    } else {
        is_already_scraped(db, file_id)?
    };
    if settled {
        opts.enable_scrape = false;
    }
    if has_sprite(db, file_id)? {
        opts.enable_preview = false;
    }
    // The sources would give the undone match again, and the move would follow it
    if opts.enable_move && db.is_scrape_undone(file_id)? {
        opts.enable_scrape = false;
    }
    // Settings scan_generate_sprite also gates pipeline preview (#96)
    if let Some(settings) = settings {
        if !settings.scan_generate_sprite {
            opts.enable_preview = false;
        }
    }
    let facts = (opts.enable_move && settings.is_some())
        .then(|| MoveFacts::load(db, file_id, names))
        .transpose()?;
    Ok((opts, facts))
}

/// The library row and whether its video is there. Marks it missing when it is not.
/// Asks the disk without the database lock.
pub fn check_on_disk(db: &Mutex<Database>, file_id: i64) -> Result<(FileRecord, bool)> {
    let lock = || {
        db.lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))
    };
    let file = lock()?.get_file_by_id(file_id)?;
    crate::file_open::asking_disk();
    if Path::new(&file.path).exists() {
        return Ok((file, true));
    }
    let guard = lock()?;
    let now = guard.get_file_by_id(file_id)?;
    if now.path != file.path {
        // Moved in the meantime, so the look was at the old place
        return Ok((now, true));
    }
    guard.update_file_status(file_id, file_status::missing)?;
    Ok((now, false))
}

/// The status after a scrape without a match. `scrape_failed` keeps a file out of every
/// automatic scrape, so it is only for a file whose sources really had nothing
pub fn settle_failed_scrape(
    db: &Database,
    file_id: i64,
    previous_status: &str,
    error: &anyhow::Error,
) -> Result<()> {
    let no_answer = error
        .downcast_ref::<ScrapeFailed>()
        .is_some_and(|failed| failed.no_answer);
    if !no_answer {
        if !has_scraped_metadata(db, file_id)? {
            db.mark_scrape_failed_clearing_choice(file_id)?;
            return Ok(());
        }
        db.clear_scrape_choice_pending(file_id)?;
    }
    // Something else may have changed it meanwhile, such as the file going missing
    if db.get_file_by_id(file_id)?.status == file_status::processing {
        db.update_file_status(file_id, file_status::after_transient_work(previous_status))?;
    }
    Ok(())
}

/// Run the full chain for one file Failure in one step does not abort the
/// watcher caller should catch and log
pub fn run_for_file(
    app: &AppHandle,
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    options: &PipelineOptions,
    settings: &AppSettings,
    stop_flag: Option<&AtomicBool>,
    suppressions: Option<&PathSuppression>,
) -> PipelineResult {
    if options.is_noop() {
        return PipelineResult {
            scrape_ok: None,
            moved_to: None,
            preview_path: None,
            final_status: String::new(),
            errors: Vec::new(),
            scrape_error: None,
            aborted: false,
        };
    }

    let mut result = PipelineResult {
        scrape_ok: None,
        moved_to: None,
        preview_path: None,
        final_status: String::new(),
        errors: Vec::new(),
        scrape_error: None,
        aborted: false,
    };

    // Near-phash / path-collision must not auto-run scrape/move/preview
    if let Ok(status) = current_status(db, file_id) {
        if status == file_status::suspected_duplicate {
            eprintln!(
                "pipeline: soft-skip suspected_duplicate file_id {}",
                file_id
            );
            let path = current_path(db, file_id).unwrap_or_default();
            emit_progress(
                app,
                PipelineProgressEvent {
                    file_id,
                    path,
                    step: "pipeline".to_string(),
                    status: "skipped".to_string(),
                    message: Some(
                        "skipped: suspected_duplicate (awaiting confirm/ignore)".to_string(),
                    ),
                    new_path: None,
                },
            );
            return result;
        }
        if status == file_status::path_collision {
            eprintln!("pipeline: soft-skip path_collision file_id {}", file_id);
            let path = current_path(db, file_id).unwrap_or_default();
            emit_progress(
                app,
                PipelineProgressEvent {
                    file_id,
                    path,
                    step: "pipeline".to_string(),
                    status: "skipped".to_string(),
                    message: Some(
                        "skipped: path_collision (awaiting suffix/skip/overwrite)".to_string(),
                    ),
                    new_path: None,
                },
            );
            return result;
        }
    }

    let initial_path = match current_path(db, file_id) {
        Ok(p) => p,
        Err(e) => {
            // Exact phash dedup may have removed the provisional row before pipeline runs
            let msg = e.to_string();
            if msg.contains("not found") || msg.contains("QueryReturnedNoRows") {
                eprintln!(
                    "pipeline: soft-skip missing file_id {} (likely exact phash dedup): {}",
                    file_id, msg
                );
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: String::new(),
                        step: "pipeline".to_string(),
                        status: "skipped".to_string(),
                        message: Some("skipped: file removed (exact phash duplicate)".to_string()),
                        new_path: None,
                    },
                );
                return result;
            }
            result.errors.push(msg);
            emit_progress(
                app,
                PipelineProgressEvent {
                    file_id,
                    path: String::new(),
                    step: "pipeline".to_string(),
                    status: "failed".to_string(),
                    message: Some(e.to_string()),
                    new_path: None,
                },
            );
            return result;
        }
    };

    if stopped(stop_flag) {
        result.aborted = true;
        return result;
    }

    // --- scrape ---
    if options.enable_scrape {
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: initial_path.clone(),
                step: "scrape".to_string(),
                status: "started".to_string(),
                message: None,
                new_path: None,
            },
        );
        match step_scrape(db, file_id, settings, app) {
            Ok(true) => {
                result.scrape_ok = Some(true);
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "scrape".to_string(),
                        status: "ok".to_string(),
                        message: None,
                        new_path: None,
                    },
                );
            }
            Ok(false) => {
                result.scrape_ok = Some(false);
                let msg = "scrape returned no result".to_string();
                result.errors.push(msg.clone());
                result.scrape_error = Some(msg.clone());
                persist_step_error(db, "scrape", file_id, &initial_path, &msg);
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "scrape".to_string(),
                        status: "failed".to_string(),
                        message: Some(msg),
                        new_path: None,
                    },
                );
            }
            Err(e) => {
                result.scrape_ok = Some(false);
                let msg = format!("scrape: {:#}", e);
                result.errors.push(msg.clone());
                result.scrape_error = Some(msg.clone());
                if e.to_string() == no_source_set_up {
                    crate::commands::persist_settings_warning(db, no_source_set_up);
                } else {
                    persist_step_error(db, "scrape", file_id, &initial_path, &msg);
                }
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "scrape".to_string(),
                        status: "failed".to_string(),
                        message: Some(e.to_string()),
                        new_path: None,
                    },
                );
            }
        }
    } else {
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: initial_path.clone(),
                step: "scrape".to_string(),
                status: "skipped".to_string(),
                message: None,
                new_path: None,
            },
        );
    }

    if stopped(stop_flag) {
        result.aborted = true;
        result.final_status = current_status(db, file_id).unwrap_or_default();
        return result;
    }

    // --- move (uses metadata when available even after scrape_failed) ---
    if options.enable_move {
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: initial_path.clone(),
                step: "move".to_string(),
                status: "started".to_string(),
                message: None,
                new_path: None,
            },
        );
        match step_move(db, file_id, settings, suppressions) {
            Ok(MoveStepOutcome::Moved(new_path)) => {
                let new_str = new_path.to_string_lossy().to_string();
                result.moved_to = Some(new_path);
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "move".to_string(),
                        status: "ok".to_string(),
                        message: None,
                        new_path: Some(new_str),
                    },
                );
            }
            Ok(MoveStepOutcome::Unchanged) => {
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "move".to_string(),
                        status: "skipped".to_string(),
                        message: Some("already organized or no metadata yet".to_string()),
                        new_path: None,
                    },
                );
            }
            Ok(MoveStepOutcome::CollisionPending { desired }) => {
                let desired_str = desired.to_string_lossy().to_string();
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "move".to_string(),
                        status: "skipped".to_string(),
                        message: Some(format!(
                            "path collision at {} (awaiting suffix/skip/overwrite)",
                            desired_str
                        )),
                        new_path: Some(desired_str),
                    },
                );
            }
            Err(e) => {
                let msg = format!("move: {:#}", e);
                result.errors.push(msg.clone());
                persist_step_error(db, "move", file_id, &initial_path, &msg);
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: initial_path.clone(),
                        step: "move".to_string(),
                        status: "failed".to_string(),
                        message: Some(e.to_string()),
                        new_path: None,
                    },
                );
            }
        }
    } else {
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: initial_path.clone(),
                step: "move".to_string(),
                status: "skipped".to_string(),
                message: None,
                new_path: None,
            },
        );
    }

    if stopped(stop_flag) {
        result.aborted = true;
        result.final_status = current_status(db, file_id).unwrap_or_default();
        return result;
    }

    // --- preview ---
    if options.enable_preview {
        let path_now = current_path(db, file_id).unwrap_or(initial_path.clone());
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: path_now.clone(),
                step: "preview".to_string(),
                status: "started".to_string(),
                message: None,
                new_path: None,
            },
        );
        let sprite_dir = crate::scanner::sprite_output_dir(&resolve_app_data_dir(app));
        match generate_preview(db, file_id, settings, &sprite_dir) {
            Ok(vtt) => {
                result.preview_path = Some(vtt.clone());
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: path_now,
                        step: "preview".to_string(),
                        status: "ok".to_string(),
                        message: None,
                        new_path: Some(vtt),
                    },
                );
            }
            Err(e) => {
                let msg = format!("preview: {:#}", e);
                result.errors.push(msg);
                emit_progress(
                    app,
                    PipelineProgressEvent {
                        file_id,
                        path: path_now,
                        step: "preview".to_string(),
                        status: "failed".to_string(),
                        message: Some(e.to_string()),
                        new_path: None,
                    },
                );
            }
        }
    } else {
        emit_progress(
            app,
            PipelineProgressEvent {
                file_id,
                path: initial_path.clone(),
                step: "preview".to_string(),
                status: "skipped".to_string(),
                message: None,
                new_path: None,
            },
        );
    }

    result.final_status = current_status(db, file_id).unwrap_or_default();
    emit_progress(
        app,
        PipelineProgressEvent {
            file_id,
            path: current_path(db, file_id).unwrap_or(initial_path),
            step: "done".to_string(),
            status: if result.errors.is_empty() {
                "ok".to_string()
            } else {
                "completed_with_errors".to_string()
            },
            message: if result.errors.is_empty() {
                None
            } else {
                Some(result.errors.join("; "))
            },
            new_path: result
                .moved_to
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
        },
    );

    result
}

/// An error here must stop the work: default rules would move files somewhere else
pub(crate) fn load_settings(app: &AppHandle) -> Result<AppSettings> {
    let store = app
        .try_state::<Mutex<SettingsStore>>()
        .context("settings are not ready")?;
    let store = store
        .lock()
        .map_err(|e| anyhow::anyhow!("Settings lock error: {}", e))?;
    store.load()
}

/// Prefer SettingsStore app_data; fall back to Tauri app_data_dir or temp (#141 N-b)
fn resolve_app_data_dir(app: &AppHandle) -> PathBuf {
    if let Some(store) = app.try_state::<Mutex<SettingsStore>>() {
        if let Ok(guard) = store.lock() {
            return guard.app_data_dir().to_path_buf();
        }
    }
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("intelligent_dam_appdata"))
}

fn current_path(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<String> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    match guard.get_file_by_id(file_id) {
        Ok(file) => Ok(file.path),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            anyhow::bail!("File id {} not found", file_id)
        }
        Err(e) => Err(e).with_context(|| format!("File id {} lookup failed", file_id)),
    }
}

fn current_status(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<String> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    let file = guard.get_file_by_id(file_id)?;
    Ok(file.status)
}

fn emit_progress(app: &AppHandle, payload: PipelineProgressEvent) {
    let _ = app.emit(pipeline_event_name, payload);
}

/// Scrape using persisted settings. Persists a match, or see [`settle_failed_scrape`]
/// Returns Ok(true) on metadata write Ok(false) should not happen; Err on I/O
fn step_scrape(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    settings: &AppSettings,
    app: &AppHandle,
) -> Result<bool> {
    let (file, on_disk) = check_on_disk(db, file_id)?;
    if !on_disk {
        anyhow::bail!("File missing on disk: {}", file.path);
    }
    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.update_file_status(file_id, file_status::processing)?;
    }
    let (file_path, phash) = (PathBuf::from(&file.path), file.phash.clone());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Failed to create tokio runtime for scrape")?;

    let known_source_ids = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard
            .get_scrape_source_ids(file_id)?
            .into_iter()
            .map(|row| (row.source, row.remote_id))
            .collect::<Vec<_>>()
    };

    // Explicit AVDC work dir under app data — do not rely on process cwd (#141 N-b)
    let avdc_dir = avdc_work_dir(&resolve_app_data_dir(app));
    if let Err(e) = std::fs::create_dir_all(&avdc_dir) {
        eprintln!(
            "warn: failed to create avdc work dir {}: {e}",
            avdc_dir.display()
        );
    }

    let scrape_outcome = runtime.block_on(scrape_metadata(
        &file_path,
        phash,
        settings,
        &known_source_ids,
        Some(avdc_dir.as_path()),
    ));

    match scrape_outcome {
        Ok(ScrapeRunResult::Matched {
            metadata: scraped_meta,
            source_type,
        }) => {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            let source_remote = scraped_meta
                .source_key
                .as_deref()
                .zip(scraped_meta.remote_id.as_deref());
            let scrape_round_id = format!(
                "{}-{}",
                file_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            guard.plan_and_persist_scrape_merge(crate::database::ScrapeMergePersistRequest {
                file_id,
                scraped: to_scrape_merge_input(&scraped_meta, source_type),
                source_remote,
                scrape_round_id: &scrape_round_id,
                status: file_status::ready,
            })?;
            Ok(true)
        }
        Ok(ScrapeRunResult::NeedsChoice { source, candidates }) => {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            // Auto pipeline cannot pick among multiple hits; park for library pending filter (#134)
            // Status stays ready (same as metadata_merge_pending) — not scrape_failed
            guard.park_scrape_choice_pending(file_id, &source, &candidates)?;
            anyhow::bail!("scrape needs manual candidate choice ({source})")
        }
        Err(e) => {
            let guard = db
                .lock()
                .map_err(|lock_err| anyhow::anyhow!("scrape failed ({}); lock: {}", e, lock_err))?;
            settle_failed_scrape(&guard, file_id, &file.status, &e)?;
            Err(e)
        }
    }
}

/// Result of the template move step (#40 surfaces collisions instead of auto-suffix)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveStepOutcome {
    Unchanged,
    Moved(PathBuf),
    CollisionPending { desired: PathBuf },
}

/// True when the source parent directory is reachable (drive not offline)
pub fn source_parent_reachable(source: &Path) -> bool {
    match source.parent() {
        None => true,
        Some(parent) if parent.as_os_str().is_empty() => true,
        Some(parent) => parent.exists(),
    }
}

/// Test hook: inject dest phash for heal / overwrite-crash identity without ffmpeg
#[cfg(any(test, feature = "test-support"))]
pub mod heal_identity_override {
    use std::cell::RefCell;

    thread_local! {
        #[allow(non_upper_case_globals)]
        static dest_phash: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub fn arm_dest_phash(hex: &str) {
        dest_phash.with(|c| *c.borrow_mut() = Some(hex.to_string()));
    }

    pub fn clear() {
        dest_phash.with(|c| *c.borrow_mut() = None);
    }

    pub fn take_dest_phash() -> Option<String> {
        dest_phash.with(|c| c.borrow_mut().take())
    }
}

/// Test hook: after FS rename succeeds, fail before heal and leave `pending_move_to` set
#[cfg(any(test, feature = "test-support"))]
pub mod finalize_move_fault {
    use std::cell::Cell;

    thread_local! {
        static LEAVE_PENDING: Cell<bool> = const { Cell::new(false) };
    }

    pub fn arm_fail_after_fs_leave_pending() {
        LEAVE_PENDING.with(|f| f.set(true));
    }

    pub fn clear() {
        LEAVE_PENDING.with(|f| f.set(false));
    }

    pub fn should_fail_after_fs_leave_pending() -> bool {
        LEAVE_PENDING.with(|f| {
            if f.get() {
                f.set(false);
                true
            } else {
                false
            }
        })
    }
}

fn resolve_dest_phash_for_heal(dest: &Path) -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(p) = heal_identity_override::take_dest_phash() {
        return Some(p);
    }
    crate::phash::calculate_video_phash(dest).ok()
}

/// Shared identity check for move heal and overwrite-crash recovery (#50 / #59 B1)
pub fn dest_matches_mover_identity(
    dest: &Path,
    mover_size: u64,
    mover_phash: Option<&str>,
) -> Result<bool> {
    if path_template::is_idam_transient_path(dest) {
        return Ok(false);
    }
    let meta = match std::fs::metadata(dest) {
        Ok(m) if m.is_file() => m,
        _ => return Ok(false),
    };
    if meta.len() != mover_size {
        return Ok(false);
    }
    let db_phash = mover_phash.map(str::trim).filter(|s| !s.is_empty());
    let Some(db_phash) = db_phash else {
        return Ok(true);
    };
    let Some(dest_phash) = resolve_dest_phash_for_heal(dest) else {
        return Ok(false);
    };
    let Some(a) = crate::phash::parse_phash_hex(db_phash) else {
        return Ok(false);
    };
    let Some(b) = crate::phash::parse_phash_hex(&dest_phash) else {
        return Ok(false);
    };
    Ok(a == b)
}

/// Confirm dest is the same file we moved
/// Size always required; when DB has phash both size and phash must match (exact)
/// Intentionally ignores `.idam-bak` / `.idam-tmp-*` sidecars from #58 overwrite
fn dest_matches_recorded_file(file: &FileRecord, dest: &Path) -> Result<bool> {
    dest_matches_mover_identity(dest, file.size, file.phash.as_deref())
}

/// #50 / #66: source gone after crash mid-move; dest present → heal Files.path
///
/// Commit only when (pending matches desired AND size/phash match), or when
/// there is no pending and size/phash alone match (legacy). Pending without
/// size/phash match → refuse and keep pending (intent ≠ success).
fn heal_move_after_crash(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    file: &FileRecord,
    source: &Path,
    desired: &Path,
) -> Result<MoveStepOutcome> {
    // Never heal onto overwrite leftovers (#59)
    if path_template::is_idam_transient_path(desired) {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.update_file_status(file_id, file_status::missing)?;
        let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
        let _ = guard.insert_error_log(
            "move",
            Some(file_id),
            source.to_str(),
            "move heal refused: desired path is an idam sidecar",
            Some(&desired.display().to_string()),
        );
        anyhow::bail!(
            "File missing on disk and desired path is idam sidecar: {}",
            source.display()
        );
    }

    if !desired.is_file() {
        // S4 / S1: parent gone (offline volume) → retryable, keep pending
        if !source_parent_reachable(source) || !source_parent_reachable(desired) {
            anyhow::bail!(
                "move heal deferred: source or dest parent unreachable (retryable): {}",
                source.display()
            );
        }
        // Source and template dest both gone (bak leftovers are not a substitute)
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
        guard.update_file_status(file_id, file_status::missing)?;
        anyhow::bail!("File missing on disk: {}", source.display());
    }

    let desired_str = desired
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Desired path is not valid UTF-8"))?
        .to_string();
    let pending_row = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.get_pending_move_row(file_id)?
    };
    let pending_matches = pending_row
        .as_ref()
        .map(|r| {
            path_template::normalize_db_path(&r.pending_move_to)
                == path_template::normalize_db_path(&desired_str)
        })
        .unwrap_or(false);
    let identity_matches = dest_matches_recorded_file(file, desired)?;

    // B1: pending matches → also require size/phash; no pending → size/phash alone
    // Pending alone is never enough; identity alone only when no pending row
    let allow = (pending_row.is_none() || pending_matches) && identity_matches;

    if pending_matches && !identity_matches {
        let dest_size = std::fs::metadata(desired).map(|m| m.len()).unwrap_or(0);
        let detail = format!(
            "source={} dest={} db_size={} dest_size={} phash={:?} pending={:?} bak_leftover={}",
            source.display(),
            desired.display(),
            file.size,
            dest_size,
            file.phash,
            pending_row.as_ref().map(|r| r.pending_move_to.as_str()),
            path_template::primary_idam_bak_path(desired).exists()
        );
        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            // Keep pending: intent recorded but dest does not match recorded file
            let _ = guard.insert_error_log(
                "move",
                Some(file_id),
                source.to_str(),
                "move heal refused: pending_move_to set but destination does not match size/phash",
                Some(&detail),
            );
        }
        anyhow::bail!(
            "move heal refused: pending_move_to set but destination does not match size/phash ({})",
            detail
        );
    }

    if !allow {
        let dest_size = std::fs::metadata(desired).map(|m| m.len()).unwrap_or(0);
        let detail = format!(
            "source={} dest={} db_size={} dest_size={} phash={:?} pending={:?} bak_leftover={}",
            source.display(),
            desired.display(),
            file.size,
            dest_size,
            file.phash,
            pending_row.as_ref().map(|r| r.pending_move_to.as_str()),
            path_template::primary_idam_bak_path(desired).exists()
        );
        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            let _ = guard.insert_error_log(
                "move",
                Some(file_id),
                source.to_str(),
                "move heal refused: destination exists but does not match recorded file",
                Some(&detail),
            );
        }
        anyhow::bail!(
            "move heal refused: destination exists but does not match recorded file ({})",
            detail
        );
    }

    // S3: same-volume fs id must match when recorded (exact-dup without bak)
    if let Some(ref row) = pending_row {
        if let Err(msg) = pending_fs_id_allows_commit(row, desired) {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            let _ = guard.insert_error_log(
                "move",
                Some(file_id),
                source.to_str(),
                "move heal refused: destination fs id does not match pending source",
                Some(&msg),
            );
            anyhow::bail!("{msg}");
        }
    }

    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        // Leave any sibling .idam-bak in place (#59); successful heal only repairs DB path
        if let Err(e) = guard.heal_moved_path(file_id, &file.path, &desired_str) {
            let detail = format!(
                "source={} dest={} err={} pending={:?}",
                source.display(),
                desired.display(),
                e,
                pending_row.as_ref().map(|r| r.pending_move_to.as_str())
            );
            let message = if detail.contains("owned by another") {
                "move heal refused: destination path owned by another Files row"
            } else {
                "move heal refused: failed to commit path repair"
            };
            let _ = guard.insert_error_log(
                "move",
                Some(file_id),
                source.to_str(),
                message,
                Some(&detail),
            );
            anyhow::bail!("{message} ({detail})");
        }
    }

    move_subtitles_along(db, file_id, source, desired);
    Ok(MoveStepOutcome::Moved(desired.to_path_buf()))
}

/// As they are connected now. The numbers saved with a move can belong to the other drive after
/// a restart; Windows saves serial numbers, which stay.
#[cfg(unix)]
fn on_different_drives(source: &Path, dest: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let drive = |path: &Path| std::fs::metadata(path).ok().map(|meta| meta.dev());
    match (source.parent().and_then(drive), drive(dest)) {
        (Some(source), Some(dest)) => source != dest,
        _ => false,
    }
}

#[cfg(not(unix))]
fn on_different_drives(_source: &Path, _dest: &Path) -> bool {
    false
}

/// S3: when pending recorded a source fs id on the same volume, dest must match it.
/// Unreadable / missing dest id → refuse (do not silently skip).
pub(crate) fn pending_fs_id_allows_commit(
    row: &crate::database::PendingMoveRow,
    dest: &Path,
) -> std::result::Result<(), String> {
    let Some(stored) = row.pending_source_fs_id() else {
        return Ok(());
    };
    if on_different_drives(Path::new(&row.path), dest) {
        return Ok(());
    }
    let dest_id = match path_template::read_fs_file_id(dest) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return Err(format!(
                "pending fs id check: dest is not a file ({})",
                dest.display()
            ));
        }
        Err(e) => {
            return Err(format!(
                "pending fs id check: failed to read dest {}: {e}",
                dest.display()
            ));
        }
    };
    if !path_template::fs_file_id_same_volume(stored, dest_id) {
        // Cross-volume: index is not comparable; size/phash already passed
        return Ok(());
    }
    if stored != dest_id {
        return Err(format!(
            "destination fs id does not match pending source (stored={stored:?} dest={dest_id:?} path={})",
            dest.display()
        ));
    }
    Ok(())
}

/// Startup refusal ErrorLog — dedupe by category+path+message (same as leftover scan)
fn insert_pending_recovery_refusal_log(
    guard: &Database,
    row: &crate::database::PendingMoveRow,
    message: &str,
    detail: &str,
) {
    match guard.has_error_log_entry("move", Some(&row.path), message) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            eprintln!(
                "warn: ErrorLog dedupe check failed for pending recovery file_id={}: {e}",
                row.file_id
            );
            return;
        }
    }
    if let Err(log_err) = guard.insert_error_log(
        "move",
        Some(row.file_id),
        Some(&row.path),
        message,
        Some(detail),
    ) {
        eprintln!(
            "warn: ErrorLog for pending recovery refusal file_id={}: {log_err}",
            row.file_id
        );
    }
}

/// #66: recover every Files row with `pending_move_to` on startup
///
/// Crash points:
/// - before FS: source still present → clear pending (retry will re-set)
/// - after FS / before DB commit: source gone, dest present → complete when
///   size/phash (and same-volume fs id) match; else refuse and keep pending
/// - after DB commit: pending already null (no-op)
pub fn recover_pending_moves(db: &Arc<Mutex<Database>>) -> Result<usize> {
    let pending_rows = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.list_pending_moves()?
    };
    let mut recovered = 0usize;
    for row in pending_rows {
        match recover_one_pending_move(db, &row) {
            Ok(true) => recovered += 1,
            Ok(false) => {}
            Err(e) => {
                eprintln!(
                    "warn: pending_move recovery failed for file_id={}: {:#}",
                    row.file_id, e
                );
                if let Ok(guard) = db.lock() {
                    let _ = guard.insert_error_log(
                        "move",
                        Some(row.file_id),
                        Some(&row.path),
                        "pending_move recovery failed",
                        Some(&format!("{e:#}")),
                    );
                }
            }
        }
    }
    Ok(recovered)
}

/// #66 S2: recover only one file's pending intent (step_move / overwrite)
///
/// Avoids racing other workers' in-flight moves by not scanning the whole table.
/// The caller holds the [`moving`] claim of this file.
pub fn recover_pending_move_for(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<bool> {
    let row = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.get_pending_move_row(file_id)?
    };
    let Some(row) = row else {
        return Ok(false);
    };
    let recovered = recover_one_pending_move(db, &row)?;
    if recovered {
        // A batch left this item open; without this, undo finds it only after a restart
        db.lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?
            .reconcile_organize_batch_items_of(Some(file_id))?;
    }
    Ok(recovered)
}

/// An overwrite was interrupted and its old video waits as `.idam-bak` on a drive that is away.
/// Whoever moves the file now would lose the note that this video has to be put back.
/// The caller holds the [`moving`] claim of this file and ran [`recover_pending_move_for`].
pub fn refuse_while_old_file_is_away(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<()> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    let Some(row) = guard.get_pending_move_row(file_id)? else {
        return Ok(());
    };
    if Path::new(&row.path).is_file() && is_pending_overwrite(&guard, &row)? {
        // The page knows by the first words that "skip" can be confirmed
        anyhow::bail!(
            "上次覆蓋中斷，原本的影片還沒放回去（{}，或同名但結尾是 -2、-3 等的檔案）。請先接回它的磁碟，資料夾被刪掉的話請先建回來，再試一次；確定拿不回來時，可以按「跳過」並確認",
            path_template::primary_idam_bak_path(Path::new(&row.pending_move_to)).display()
        );
    }
    Ok(())
}

/// The user confirmed that the old video of an interrupted overwrite will not be put back.
/// Without this, a drive that never returns blocks the file for good.
pub fn give_up_old_file(db: &Arc<Mutex<Database>>, file_id: i64) -> Result<()> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    let Some(row) = guard.get_pending_move_row(file_id)? else {
        return Ok(());
    };
    // Only the usual name: an older .idam-bak in the folder makes it end in -2 or more
    let bak = path_template::primary_idam_bak_path(Path::new(&row.pending_move_to));
    guard.insert_error_log_with_level(
        "path_collision",
        Some(file_id),
        bak.to_str(),
        "使用者確認跳過：上次覆蓋中斷，原本的影片不會自動放回去，要自己改回原名。是這個檔案，或同名但結尾是 -2、-3 等的檔案，改名前先確認內容",
        Some(&format!("原名：{}；同一個資料夾可能還有沒寫完的 .idam-tmp 檔", row.pending_move_to)),
        "warn",
    )?;
    guard.clear_pending_move_to_logged(file_id, Some(&row.path))?;
    Ok(())
}

fn recover_one_pending_move(
    db: &Arc<Mutex<Database>>,
    row: &crate::database::PendingMoveRow,
) -> Result<bool> {
    let source = Path::new(&row.path);
    let dest = Path::new(&row.pending_move_to);

    if !source_parent_reachable(source) {
        // Offline source volume — leave pending for a later retry
        return Ok(false);
    }

    // Crash before the source was gone → abandon intent and tidy up after it
    if source.is_file() {
        path_template::discard_unfinished_copies(dest);
        let lock = || {
            db.lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))
        };
        let overwrite = is_pending_overwrite(&*lock()?, row)?;
        if overwrite {
            if !source_parent_reachable(dest) {
                // The original waits on an offline drive: look again next time
                return Ok(false);
            }
            // Reads whole videos, so without the database lock
            if let Some((message, detail)) = restore_original_after_crash(source, dest)? {
                let _ = lock()?.insert_error_log(
                    "path_collision",
                    Some(row.file_id),
                    Some(&row.pending_move_to),
                    message,
                    Some(&detail),
                );
            }
        }
        let guard = lock()?;
        guard.clear_pending_move_to_logged(row.file_id, Some(&row.path))?;
        return Ok(true);
    }

    // S1: dest volume offline (absolute template on another disk) → keep pending
    if !source_parent_reachable(dest) {
        return Ok(false);
    }

    if path_template::is_idam_transient_path(dest) {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.clear_pending_move_to_logged(row.file_id, Some(&row.path))?;
        guard.update_file_status(row.file_id, file_status::missing)?;
        return Ok(true);
    }

    if !dest.is_file() {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.clear_pending_move_to_logged(row.file_id, Some(&row.path))?;
        guard.update_file_status(row.file_id, file_status::missing)?;
        return Ok(true);
    }

    // B1: pending means intent — also require size/phash before commit
    let identity_ok = dest_matches_mover_identity(dest, row.size, row.phash.as_deref())?;
    if !identity_ok {
        let dest_size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        let detail = format!(
            "source={} dest={} db_size={} dest_size={} phash={:?}",
            row.path, row.pending_move_to, row.size, dest_size, row.phash
        );
        let message =
            "pending_move recovery refused: destination does not match size/phash; keeping pending";
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        insert_pending_recovery_refusal_log(&guard, row, message, &detail);
        return Ok(false);
    }

    // S3: same-volume fs id must match when recorded
    if let Err(msg) = pending_fs_id_allows_commit(row, dest) {
        let message =
            "pending_move recovery refused: destination fs id does not match pending source; keeping pending";
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        insert_pending_recovery_refusal_log(&guard, row, message, &msg);
        return Ok(false);
    }

    commit_recovered_move(db, row)?;
    move_subtitles_along(db, row.file_id, source, dest);
    Ok(true)
}

fn commit_recovered_move(
    db: &Arc<Mutex<Database>>,
    row: &crate::database::PendingMoveRow,
) -> Result<()> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    if is_pending_overwrite(&guard, row)? {
        guard.commit_path_collision_overwrite(
            row.file_id,
            &row.path,
            &row.pending_move_to,
            false,
        )?;
        let _ = guard.insert_error_log(
            "path_collision",
            Some(row.file_id),
            Some(&row.pending_move_to),
            "completed overwrite from pending_move_to on startup recovery",
            Some(&format!("source={} dest={}", row.path, row.pending_move_to)),
        );
        return Ok(());
    }

    guard.finish_recovered_move(row.file_id, &row.path, &row.pending_move_to)
        .map_err(Into::into)
}

/// The interrupted move was the user's "overwrite", not a plain move.
/// The status does not tell: while the drive was away, it became missing.
fn is_pending_overwrite(guard: &Database, row: &crate::database::PendingMoveRow) -> Result<bool> {
    let collision = guard.get_pending_path_collision(row.file_id)?;
    Ok(collision.is_some_and(|c| {
        path_template::normalize_db_path(&c.desired_path)
            == path_template::normalize_db_path(&row.pending_move_to)
    }))
}

/// The overwrite never happened, so the file it set aside goes back to its place.
/// Returns what to write to the error log.
fn restore_original_after_crash(
    source: &Path,
    dest: &Path,
) -> Result<Option<(&'static str, String)>> {
    let bak = match path_template::lookup_occupant_bak(dest) {
        path_template::OccupantBakLookup::Missing => return Ok(None),
        path_template::OccupantBakLookup::Primary(bak) => bak,
        path_template::OccupantBakLookup::Ambiguous { extras } => {
            return Ok(Some((
                "interrupted overwrite: the original is one of several .idam-bak files, rename it back",
                format!("{extras:?}"),
            )))
        }
    };
    if dest.exists() {
        // Our copy, left there while nobody could tell whether the source was gone
        if !path_template::same_content(source, dest).unwrap_or(false) {
            return Ok(Some((
                "interrupted overwrite: another file is in the original's place, the original stays as .idam-bak",
                bak.display().to_string(),
            )));
        }
        path_template::remove_file_even_read_only(dest)?;
    }
    move_file(&bak, dest)?;
    Ok(Some((
        "restored the original after an interrupted overwrite",
        bak.display().to_string(),
    )))
}

/// Render template move on disk then update Files.path
/// On collision records PathCollisions and awaits UI (suffix / skip / overwrite)
/// On DB update failure rolls the file back so DB never points at a wrong path
/// #50: when source is gone but template dest matches recorded size heal DB path
fn step_move(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    settings: &AppSettings,
    suppressions: Option<&PathSuppression>,
) -> Result<MoveStepOutcome> {
    let template = settings.output_template.trim();
    if template.is_empty() {
        anyhow::bail!("output_template is empty");
    }

    // A batch may be copying this file: what looks like a crash leftover is still in use.
    // Failing instead would use up the retries, which come without a pause.
    let _moving = moving::claim(db, Work::File(file_id));

    let mut names = StudioNames::default();
    let (source, ctx, base_dir) = {
        let lock = || {
            db.lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))
        };
        let facts = MoveFacts::load(&*lock()?, file_id, &mut names)?;
        crate::file_open::asking_disk();
        // #126 S2: excluded paths stay put
        if settings.is_organize_path_excluded(&facts.path) {
            return Ok(MoveStepOutcome::Unchanged);
        }
        let source = PathBuf::from(&facts.path);
        let chose_numbered = |desired: &Path| chose_numbered_name(db, file_id, desired);
        // Missing sources continue below to crash recovery
        if source.is_file()
            && (lacks_organize_metadata(facts.meta.as_ref())
                || is_at_destination(&facts, settings, &mut names, chose_numbered)?)
        {
            return Ok(MoveStepOutcome::Unchanged);
        }
        let MoveFacts {
            meta, first_actor, ..
        } = facts;
        let first_actor = first_actor.as_deref();
        // #124 relative templates join organize_output_root when configured
        let base_dir = settings.organize_base_dir_for(&source);
        // #128 fold studio folder spelling (disk → DB → first)
        let studio_resolved = names.resolve(
            meta.as_ref().and_then(|m| m.studio.as_deref()),
            &base_dir,
        );
        let ctx = TemplateContext::from_metadata(
            &source,
            studio_resolved.as_deref(),
            meta.as_ref().and_then(|m| m.release_date.as_deref()),
            meta.as_ref().and_then(|m| m.title.as_deref()),
            first_actor,
            &settings.number_rules,
        );
        (source, ctx, base_dir)
    };

    let desired = template_destination(settings, &ctx, &source, &base_dir)?;
    // If rendered path is the source itself skip (no collision / no move)
    if path_template::paths_equal(&source, &desired) {
        if source.is_file() {
            return Ok(MoveStepOutcome::Unchanged);
        }
        // Path equal but file gone → true missing
        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard.update_file_status(file_id, file_status::missing)?;
        }
        anyhow::bail!("File missing on disk: {}", source.display());
    }

    // #66 S2: finish this file's pending intent only (do not scan the whole table)
    {
        let pending = {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard.get_pending_move_to(file_id)?
        };
        if pending.is_some() {
            let _ = recover_pending_move_for(db, file_id)?;
            refuse_while_old_file_is_away(db, file_id)?;
            // Reload source after recovery may have updated Files.path
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            let refreshed = guard.get_file_by_id(file_id)?;
            let desired_str = desired
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Desired path is not valid UTF-8"))?;
            if path_template::normalize_db_path(&refreshed.path)
                == path_template::normalize_db_path(desired_str)
            {
                return Ok(MoveStepOutcome::Moved(desired));
            }
        }
    }

    let (source, file_snapshot) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let file = guard.get_file_by_id(file_id)?;
        (PathBuf::from(&file.path), file)
    };

    // #50 crash recovery before collision / finalize
    if !source.is_file() {
        // S4: offline volume looks like a missing source — do not heal or mark missing
        if !source_parent_reachable(&source) {
            anyhow::bail!(
                "move heal deferred: source parent unreachable (retryable): {}",
                source.display()
            );
        }
        return heal_move_after_crash(db, file_id, &file_snapshot, &source, &desired);
    }

    // Before collision handling too: resolving it later moves the file without settings
    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let studios = names.library(HashMap::new);
        folder_tags::tag_source_folders(&guard, file_id, &source, settings, studios)?;
    }

    // #40: do not auto-suffix; pause for UI when destination already exists
    if destination_collides(&source, &desired) {
        let desired_str = desired
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Desired path is not valid UTF-8"))?
            .to_string();
        // #59: after skip, same desired path must not re-enter path_collision
        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            if guard.has_skipped_same_path_collision(file_id, &desired_str)? {
                return Ok(MoveStepOutcome::Unchanged);
            }
        }
        let occupant_id = {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard
                .find_file_occupying_path(&desired_str, file_id)?
                .map(|f| f.id)
        };
        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard
                .mark_path_collision_atomic(file_id, &desired_str, occupant_id)
                .map_err(|e| anyhow::anyhow!("Failed to mark path collision: {}", e))?;
        }
        return Ok(MoveStepOutcome::CollisionPending { desired });
    }

    finalize_move(db, file_id, &source, &desired, suppressions)?;
    Ok(MoveStepOutcome::Moved(desired))
}

/// What a queue worker does; true when it moved the file
#[cfg(test)]
pub fn step_move_for_test(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    settings: &AppSettings,
) -> Result<bool> {
    Ok(matches!(step_move(db, file_id, settings, None)?, MoveStepOutcome::Moved(_)))
}

/// Perform filesystem move + Files.path update (shared by pipeline and collision resolve)
pub fn finalize_move(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    source: &Path,
    dest: &Path,
    suppressions: Option<&PathSuppression>,
) -> Result<()> {
    finalize_move_inner(
        db,
        file_id,
        source,
        dest,
        suppressions,
        crate::database::OrganizedAtWrite::MarkNow,
    )
}

/// Like [`finalize_move`] but controls `organized_at` in the path-commit transaction (#73 undo)
pub fn finalize_move_with_organized(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    source: &Path,
    dest: &Path,
    suppressions: Option<&PathSuppression>,
    organized: crate::database::OrganizedAtWrite,
) -> Result<()> {
    finalize_move_inner(db, file_id, source, dest, suppressions, organized)
}

/// Nothing removes the copy later, so tell the user where it takes up space
fn log_copy_left_behind(db: &Arc<Mutex<Database>>, file_id: i64, err: &anyhow::Error) {
    let Some(copy) = path_template::copy_left_behind(err) else {
        return;
    };
    if let Ok(guard) = db.lock() {
        let _ = guard.insert_error_log(
            "move",
            Some(file_id),
            copy.to_str(),
            "搬移失敗，它的複本刪不掉，可能還留在這裡佔用空間；確認原本的影片還在後，可以自行刪除",
            Some(&format!("{err:#}")),
        );
    }
}

fn finalize_move_inner(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    source: &Path,
    dest: &Path,
    suppressions: Option<&PathSuppression>,
    organized: crate::database::OrganizedAtWrite,
) -> Result<()> {
    let new_path_str = dest
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Destination path is not valid UTF-8"))?
        .to_string();

    // #66: durable intent + optional source fs id before any filesystem rename
    if !source.is_file() {
        anyhow::bail!("Source is not a file: {}", source.display());
    }
    // A batch comes here without looking at an interrupted overwrite first
    if refuse_while_old_file_is_away(db, file_id).is_err() {
        recover_pending_move_for(db, file_id)?;
        refuse_while_old_file_is_away(db, file_id)?;
    }
    // Windows: missing index → None (size/phash only); other IO errors degrade too
    let source_fs_id = path_template::read_fs_file_id(source).unwrap_or_else(|e| {
        eprintln!(
            "warn: source fs id unavailable ({}): {e}; pending without fs id",
            source.display()
        );
        None
    });
    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard
            .set_pending_move_to(file_id, &new_path_str, source_fs_id)
            .map_err(|e| anyhow::anyhow!("Failed to set pending_move_to: {}", e))?;
    }

    // Suppress before the rename so recursive watch events are ignored
    if let Some(supp) = suppressions {
        supp.suppress(dest);
    }

    if let Err(e) = move_file(source, dest)
        .with_context(|| format!("Failed to move {} → {}", source.display(), dest.display()))
    {
        // The new file may be the only one left: recovery finishes the move later
        if path_template::copy_was_kept(&e) {
            return Err(e);
        }
        log_copy_left_behind(db, file_id, &e);
        // Pre-FS failure: drop intent so startup does not try to complete a no-op
        if let Ok(guard) = db.lock() {
            let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
        }
        return Err(e);
    }

    // Test hook: FS moved + pending set, heal never runs (simulates crash mid-finalize)
    #[cfg(any(test, feature = "test-support"))]
    if finalize_move_fault::should_fail_after_fs_leave_pending() {
        return Err(anyhow::anyhow!(
            "injected finalize failure after FS move (pending left set)"
        ));
    }

    if let Some(supp) = suppressions {
        supp.suppress(dest);
    }

    // Short lock: path update + clear pending when DB still references the old source
    let update_result = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let file = guard.get_file_by_id(file_id)?;
        if Path::new(&file.path) != source {
            Err(anyhow::anyhow!(
                "Files.path changed during move (expected {} got {})",
                source.display(),
                file.path
            ))
        } else {
            // heal clears pending_move_to and applies organized_at in the same transaction
            guard
                .heal_moved_path_with_organized(file_id, &file.path, &new_path_str, organized)
                .map_err(|e| anyhow::anyhow!("Failed to commit moved path: {}", e))
        }
    };

    if let Err(e) = update_result {
        if let Err(rb) = rollback_move(dest, source) {
            // Leave pending_move_to set so startup / step_move can finish the commit
            return Err(e).context(format!(
                "DB path update failed and rollback also failed: {:#}",
                rb
            ));
        }
        // FS rolled back to source — clear stale intent
        if let Ok(guard) = db.lock() {
            let _ = guard.clear_pending_move_to_logged(file_id, source.to_str());
        }
        return Err(e).context("DB path update failed file rolled back to original location");
    }

    move_subtitles_along(db, file_id, source, dest);
    Ok(())
}

/// The video is already in place, so a subtitle left behind is logged, not an error
pub fn move_subtitles_along(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    source: &Path,
    dest: &Path,
) {
    for (path, reason) in crate::subtitles::follow_video(source, dest) {
        let Ok(guard) = db.lock() else { return };
        if let Err(e) = guard.insert_error_log_with_level(
            "move",
            Some(file_id),
            path.to_str(),
            "字幕檔沒有跟著影片搬移",
            Some(&reason),
            "warn",
        ) {
            eprintln!("pipeline: failed to write ErrorLog: {e}");
        }
    }
}

/// Making a preview takes minutes: a status set by something else meanwhile stays
fn restore_status_after_preview(
    db: &Database,
    file_id: i64,
    previous: &str,
    next: &str,
) -> Result<()> {
    let now = db.get_file_by_id(file_id)?.status;
    if now == file_status::processing || now == previous {
        db.update_file_status(file_id, next)?;
    }
    Ok(())
}

/// Make one preview into `sprite_dir`; a failure goes to ErrorLog
pub fn generate_preview(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    settings: &AppSettings,
    sprite_dir: &Path,
) -> Result<String> {
    step_preview(db, file_id, settings, sprite_dir).inspect_err(|e| {
        let path = current_path(db, file_id).unwrap_or_default();
        let msg = format!("preview: {e:#}");
        if msg.contains("磁碟剩餘空間不足") {
            persist_step_error_with_level(
                db,
                disk_space_error_category,
                file_id,
                &path,
                &msg,
                "warn",
            );
        } else {
            persist_step_error(db, "ffmpeg", file_id, &path, &msg);
        }
    })
}

fn step_preview(
    db: &Arc<Mutex<Database>>,
    file_id: i64,
    settings: &AppSettings,
    sprite_dir: &Path,
) -> Result<String> {
    let media_options = MediaGenOptions::from(settings);
    let (file_path, previous_status) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let file = guard.get_file_by_id(file_id)?;
        if !Path::new(&file.path).exists() {
            guard.update_file_status(file_id, file_status::missing)?;
            anyhow::bail!("File missing on disk: {}", file.path);
        }
        let previous = file.status.clone();
        // Only mark processing when allowed (preserve scrape_failed until work ends)
        if file_status::allows_transient_processing(&previous)
            || previous == file_status::scrape_failed
        {
            // Preview is transient for ready; for scrape_failed we still flip to
            // processing then restore via after_transient_work
            guard.update_file_status(file_id, file_status::processing)?;
        }
        (PathBuf::from(&file.path), previous)
    };

    // A new name each time: a failed try must not remove the preview in use
    let sprite_path = crate::scanner::unique_sprite_staging_path(sprite_dir, file_id);

    if let Err(msg) = fs_create_dir_all(sprite_dir)
        .map_err(|e| format!("{e:#}"))
        .and_then(|()| disk_space::ensure_min_free_disk(sprite_dir, media_options.min_free_disk_mb))
    {
        if let Ok(guard) = db.lock() {
            let _ =
                restore_status_after_preview(&guard, file_id, &previous_status, &previous_status);
        }
        anyhow::bail!("{msg}");
    }

    let vtt_path_str = match ffmpeg::generate_sprite_sheet_blocking(
        &file_path,
        &sprite_path,
        ffmpeg::sprite_grid_from_density(media_options.thumbnail_density),
    ) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_file(&sprite_path);
            let _ = std::fs::remove_file(sprite_path.with_extension("vtt"));
            let guard = db.lock().map_err(|lock_err| {
                anyhow::anyhow!("preview failed ({}); lock: {}", e, lock_err)
            })?;
            let _ =
                restore_status_after_preview(&guard, file_id, &previous_status, &previous_status);
            return Err(e);
        }
    };

    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let replaced = guard.get_metadata(file_id)?.and_then(|m| m.sprite_sheet_path);
        guard.set_sprite_sheet_path(file_id, &vtt_path_str)?;
        let next = file_status::after_transient_work(&previous_status);
        restore_status_after_preview(&guard, file_id, &previous_status, next)?;
        // Only ever clean up inside our own folder
        let ours = |p: &PathBuf| p.parent() == Some(sprite_dir);
        if let Some(old) = replaced.map(PathBuf::from).filter(ours) {
            let _ = std::fs::remove_file(old.with_extension("jpg"));
            let _ = std::fs::remove_file(old);
        }
    }

    Ok(vtt_path_str)
}

fn fs_create_dir_all(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("Failed to create directory {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path_template::TemplateContext;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = crate::test_dir().join(format!(
            "idam_pipe_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open_db() -> Database {
        Database::new(":memory:").expect("db")
    }

    /// Previews used to go to the system temp folder, which gets wiped
    #[test]
    fn preview_goes_to_the_sprite_folder_and_replaces_only_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let sprite_dir = dir.path().join("sprites");
        let video = dir.path().join("a.mp4");
        fs::write(&video, b"not a video").unwrap();
        fs::create_dir_all(&sprite_dir).unwrap();
        let old = sprite_dir.join("sprite_1.vtt");
        fs::write(&old, b"old").unwrap();
        fs::write(old.with_extension("jpg"), b"old").unwrap();
        let settings = AppSettings {
            min_free_disk_mb: 0,
            ..AppSettings::default()
        };

        let db = open_db();
        let file_id = db.insert_file(video.to_str().unwrap(), 11, None).unwrap();
        db.set_sprite_sheet_path(file_id, old.to_str().unwrap()).unwrap();
        let status = db.get_file_by_id(file_id).unwrap().status;
        let db = Arc::new(Mutex::new(db));
        let files = || fs::read_dir(&sprite_dir).unwrap().count();

        generate_preview(&db, file_id, &settings, &sprite_dir).unwrap_err();
        {
            let guard = db.lock().unwrap();
            assert_eq!(guard.get_file_by_id(file_id).unwrap().status, status);
            assert_eq!(guard.list_error_logs(5).unwrap().len(), 1);
        }
        assert!(old.exists() && old.with_extension("jpg").exists());
        assert_eq!(files(), 2);

        if !ffmpeg::check_ffmpeg_available() {
            return;
        }
        let made = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i"])
            .args(["testsrc=size=160x120:rate=10", "-t", "2", "-y"])
            .arg(&video)
            .status()
            .unwrap();
        assert!(made.success());
        let vtt = generate_preview(&db, file_id, &settings, &sprite_dir).unwrap();
        let guard = db.lock().unwrap();
        let saved = guard.get_metadata(file_id).unwrap().unwrap();
        assert_eq!(saved.sprite_sheet_path.as_deref(), Some(vtt.as_str()));
        assert_eq!(Path::new(&vtt).parent(), Some(sprite_dir.as_path()));
        assert_eq!(files(), 2, "the replaced preview is gone");
    }

    #[test]
    fn a_run_without_any_step_is_a_noop() {
        assert!(!PipelineOptions::default().is_noop());
        let noop = PipelineOptions {
            enable_scrape: false,
            enable_move: false,
            enable_preview: false,
        };
        assert!(noop.is_noop());
    }

    #[test]
    fn destination_equals_source_false_for_leftover_under_old_layout_when_root_set() {
        // #126 B1: organize root /library leftover at /inbox/Studio/One.mp4
        // must NOT be judged already-organized via ends_with
        let dir = unique_temp_dir("b1_leftover");
        let out_root = dir.join("library");
        let leftover = dir.join("inbox").join("Studio").join("One.mp4");
        fs::create_dir_all(leftover.parent().unwrap()).unwrap();
        fs::create_dir_all(&out_root).unwrap();
        fs::write(&leftover, b"payload").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(leftover.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("One".to_string()),
            studio: Some("Studio".to_string()),
            release_date: Some("2024-01-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            organize_output_root: out_root.to_string_lossy().to_string(),
            ..AppSettings::default()
        };

        let db = Mutex::new(db);
        assert!(
            !destination_equals_source(&db, file_id, &settings, &mut StudioNames::default())
                .expect("check"),
            "leftover under old inbox layout must still need a move"
        );
        let db = db.into_inner().unwrap();
        let opts =
            options_for_existing_file(&db, file_id, &PipelineOptions::default(), Some(&settings))
                .expect("opts");
        assert!(
            opts.enable_move,
            "one-click / manual enqueue must keep move enabled"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn destination_equals_source_true_for_minority_studio_casing_already_organized() {
        // #128 B1: empty organize_output_root + relative template
        // File already at .../studio/One.mp4 while DB majority spelling is Studio
        // must stay put (not nest .../studio/Studio/One.mp4)
        let dir = unique_temp_dir("studio_case_already");
        let organized = dir.join("inbox").join("studio").join("One.mp4");
        fs::create_dir_all(organized.parent().unwrap()).unwrap();
        fs::write(&organized, b"payload").unwrap();

        let db = open_db();
        // Majority Studio (2) vs minority studio (1) on the organized file
        let majority_a = dir.join("other").join("a.mp4");
        let majority_b = dir.join("other").join("b.mp4");
        fs::create_dir_all(majority_a.parent().unwrap()).unwrap();
        fs::write(&majority_a, b"a").unwrap();
        fs::write(&majority_b, b"b").unwrap();
        let mut organized_id = 0i64;
        for (path, title, studio) in [
            (&majority_a, "A", "Studio"),
            (&majority_b, "B", "Studio"),
            (&organized, "One", "studio"),
        ] {
            let id = db
                .insert_file(path.to_str().unwrap(), 1, None)
                .expect("insert");
            db.update_metadata(&Metadata {
                file_id: id,
                title: Some(title.to_string()),
                studio: Some(studio.to_string()),
                release_date: Some("2024-01-01".to_string()),
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: Some("test".to_string()),
            })
            .unwrap();
            if path == &organized {
                organized_id = id;
            }
        }
        let file_id = organized_id;

        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            organize_output_root: String::new(),
            ..AppSettings::default()
        };

        let db = Mutex::new(db);
        assert!(
            destination_equals_source(&db, file_id, &settings, &mut StudioNames::default())
                .expect("check"),
            "minority-casing file already under matching studio folder must be organized"
        );
        let db = db.into_inner().unwrap();
        let opts =
            options_for_existing_file(&db, file_id, &PipelineOptions::default(), Some(&settings))
                .expect("opts");
        assert!(
            !opts.enable_move,
            "re-enqueue must not plan a nested studio move"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_unchanged_when_path_excluded() {
        // #126 S2
        let dir = unique_temp_dir("move_exclude");
        let games = dir.join("games").join("skip.mp4");
        fs::create_dir_all(games.parent().unwrap()).unwrap();
        fs::write(&games, b"payload").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(games.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Skip".to_string()),
            studio: Some("Studio".to_string()),
            release_date: Some("2024-01-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            organize_exclude_paths: vec![dir.join("games").to_string_lossy().to_string()],
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("move");
        assert_eq!(outcome, MoveStepOutcome::Unchanged);
        assert!(games.is_file(), "excluded file must stay");
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(
            path_template::normalize_db_path(&file.path),
            path_template::normalize_db_path(games.to_str().unwrap())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_updates_path_after_success() {
        let dir = unique_temp_dir("move_ok");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"payload").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("move ok");
        let MoveStepOutcome::Moved(moved) = outcome else {
            panic!("expected Moved got {outcome:?}");
        };

        assert!(moved.exists());
        assert!(!src.exists());
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(Path::new(&file.path), moved.as_path());
        assert!(file.path.contains("StudioA"));
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_records_path_collision_instead_of_auto_suffix() {
        let dir = unique_temp_dir("collide_ui");
        let src = dir.join("incoming.mp4");
        let occupied = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        fs::write(&src, b"new").unwrap();
        fs::write(&occupied, b"old").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("collision ok");
        match outcome {
            MoveStepOutcome::CollisionPending { desired } => {
                assert_eq!(desired, occupied);
            }
            other => panic!("expected CollisionPending got {other:?}"),
        }
        assert!(src.exists(), "source must stay until user resolves");
        assert_eq!(fs::read(&occupied).unwrap(), b"old");
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(file.status, file_status::path_collision);
        assert!(guard.get_pending_path_collision(file_id).unwrap().is_some());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Going offline replaces path_collision with missing, then ready
    #[test]
    fn a_collision_that_solved_itself_is_not_left_pending() {
        let dir = unique_temp_dir("collide_gone");
        let src = dir.join("incoming.mp4");
        let occupied = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        fs::write(&src, b"new").unwrap();
        fs::write(&occupied, b"old").unwrap();
        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 3, None).unwrap();
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();
        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let first = step_move(&arc, file_id, &settings, None).expect("collision");
        assert!(matches!(first, MoveStepOutcome::CollisionPending { .. }));
        {
            let guard = arc.lock().unwrap();
            guard.update_file_status(file_id, file_status::missing).unwrap();
            assert!(guard.reconcile_file_missing_status(file_id).unwrap());
        }
        fs::remove_file(&occupied).unwrap();

        let second = step_move(&arc, file_id, &settings, None).expect("move");
        assert_eq!(second, MoveStepOutcome::Moved(occupied));
        let guard = arc.lock().unwrap();
        assert!(guard.get_pending_path_collision(file_id).unwrap().is_none());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_skips_same_desired_after_user_skip() {
        // #59: after skip, re-running move must not re-enter path_collision
        let dir = unique_temp_dir("collide_skip_once");
        let src = dir.join("incoming.mp4");
        let occupied = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        fs::write(&src, b"new").unwrap();
        fs::write(&occupied, b"old").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let first = step_move(&arc, file_id, &settings, None).expect("collision");
        assert!(matches!(first, MoveStepOutcome::CollisionPending { .. }));
        {
            let guard = arc.lock().unwrap();
            guard.resolve_path_collision(file_id, "skip").expect("skip");
            assert_eq!(
                guard.get_file_by_id(file_id).unwrap().status,
                file_status::ready
            );
        }
        let second = step_move(&arc, file_id, &settings, None).expect("second");
        assert_eq!(second, MoveStepOutcome::Unchanged);
        let guard = arc.lock().unwrap();
        assert_eq!(
            guard.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );
        assert!(guard.get_pending_path_collision(file_id).unwrap().is_none());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    /// #61 / #58: occupant row inserted with native `dir.join(..).join(..)` must
    /// still be found by find_file_occupying_path after template render.
    /// Before the fix Windows CI failed here (mixed `/` vs `\`).
    #[test]
    fn step_move_collision_finds_occupant_inserted_with_native_path() {
        let dir = unique_temp_dir("collide_native_occ");
        let src = dir.join("incoming.mp4");
        // Native OS separators — must match render_output_path after #61
        let occupied = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        fs::write(&src, b"new").unwrap();
        fs::write(&occupied, b"old").unwrap();

        let db = open_db();
        let occupant_id = db
            .insert_file(occupied.to_str().unwrap(), 3, None)
            .expect("occupant");
        let file_id = db
            .insert_file(src.to_str().unwrap(), 7, None)
            .expect("mover");
        assert_ne!(occupant_id, file_id);
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };

        #[cfg(windows)]
        {
            let rendered = render_output_path(
                &settings.output_template,
                &TemplateContext::from_metadata(
                    &src,
                    Some("StudioA"),
                    Some("2024-06-01"),
                    Some("Demo"),
                    None,
                    &[],
                ),
                src.parent().unwrap(),
            )
            .expect("render");
            let rendered_s = rendered.to_string_lossy();
            assert!(
                !rendered_s.contains('/'),
                "precondition for #61: rendered path has no '/': {rendered_s}"
            );
            assert_eq!(rendered, occupied);
        }

        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("collision ok");
        match outcome {
            MoveStepOutcome::CollisionPending { desired } => {
                assert_eq!(desired, occupied);
            }
            other => panic!("expected CollisionPending got {other:?}"),
        }

        let guard = arc.lock().unwrap();
        let pending = guard
            .get_pending_path_collision(file_id)
            .unwrap()
            .expect("pending collision");
        assert_eq!(
            pending.occupant_file_id,
            Some(occupant_id),
            "occupant inserted via native Path::join must be found (#58/#61)"
        );
        assert_eq!(
            guard
                .find_file_occupying_path(occupied.to_str().unwrap(), file_id)
                .unwrap()
                .map(|f| f.id),
            Some(occupant_id)
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_leaves_db_unchanged_when_source_missing() {
        let db = open_db();
        let file_id = db
            .insert_file("/tmp/idam-missing-pipeline-xyz.mp4", 1, None)
            .unwrap();
        let settings = AppSettings {
            output_template: "{{title}}.mp4".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("should fail");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("missing"),
            "expected missing-file error got {}",
            err
        );
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(
            file.path,
            path_template::normalize_db_path("/tmp/idam-missing-pipeline-xyz.mp4")
        );
        assert_eq!(file.status, file_status::missing);
    }

    #[test]
    fn step_move_heals_db_path_after_crash_mid_move() {
        // Simulate FS move succeeded then crash before Files.path update (#50)
        let dir = unique_temp_dir("heal_ok");
        let src = dir.join("ABC-100.mp4");
        let payload = b"heal-payload-bytes";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        // Crash mid-move: bytes already at dest, DB still points at source
        fs::rename(&src, &desired).unwrap();
        fs::write(dir.join("ABC-100.srt"), "text").unwrap();
        assert!(!src.exists());
        assert!(desired.exists());

        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("heal ok");
        let MoveStepOutcome::Moved(moved) = outcome else {
            panic!("expected Moved got {outcome:?}");
        };
        assert_eq!(moved, desired);
        assert!(desired.exists(), "must not re-move or delete dest");
        assert!(!src.exists());
        assert_eq!(fs::read(&desired).unwrap(), payload);
        assert!(desired.with_extension("srt").exists());

        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(Path::new(&file.path), desired.as_path());
        assert_ne!(file.status, file_status::missing);
        assert!(
            guard.list_error_logs(20).unwrap().is_empty(),
            "successful heal must not write ErrorLog"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heal_refuses_size_mismatch_and_logs_error() {
        let dir = unique_temp_dir("heal_bad");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"original-seven").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 14, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        // Different file already at dest (wrong size vs DB)
        fs::write(&desired, b"OTHER").unwrap();
        fs::remove_file(&src).unwrap();

        let old_path = src.to_str().unwrap().to_string();
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("heal must refuse");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("heal refused") || msg.contains("does not match"),
            "expected heal-refuse error got {err}"
        );

        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(file.path, old_path, "must not overwrite DB path");
        assert_ne!(file.status, file_status::missing);
        let logs = guard.list_error_logs(20).unwrap();
        assert!(
            logs.iter().any(|e| {
                e.category == "move"
                    && e.message.contains("heal refused")
                    && e.detail.as_deref().unwrap_or("").contains("db_size=")
            }),
            "expected ErrorLog on heal refuse got {logs:?}"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heal_refuses_same_size_different_phash() {
        let dir = unique_temp_dir("heal_phash");
        let src = dir.join("ABC-100.mp4");
        let payload = b"same-size-payload!";
        fs::write(&src, payload).unwrap();

        let db_phash = "0123456789abcdef";
        let db = open_db();
        let file_id = db
            .insert_file(
                src.to_str().unwrap(),
                payload.len() as u64,
                Some(db_phash.into()),
            )
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();

        heal_identity_override::arm_dest_phash("fedcba9876543210");
        let old_path = src.to_str().unwrap().to_string();
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("phash mismatch");
        heal_identity_override::clear();
        assert!(
            err.to_string().contains("heal refused"),
            "expected heal refuse got {err}"
        );

        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(file.path, old_path);
        assert!(
            guard
                .list_error_logs(20)
                .unwrap()
                .iter()
                .any(|e| { e.category == "move" && e.message.contains("heal refused") }),
            "ErrorLog required on phash mismatch"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heals_same_size_when_no_phash() {
        // S3: without recorded phash, size alone is enough
        let dir = unique_temp_dir("heal_nophash");
        let src = dir.join("ABC-100.mp4");
        let payload = b"size-only-identity";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();

        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("heal");
        assert!(matches!(outcome, MoveStepOutcome::Moved(_)));
        let guard = arc.lock().unwrap();
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            desired.as_path()
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heal_after_reconcile_restores_ready() {
        // S2: reconcile marks missing while DB still points at old path; heal → ready
        let dir = unique_temp_dir("heal_recon");
        let src = dir.join("ABC-100.mp4");
        let payload = b"reconcile-then-heal";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();

        assert!(db.reconcile_file_missing_status(file_id).expect("reconcile"));
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::missing
        );

        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("heal");
        assert!(matches!(outcome, MoveStepOutcome::Moved(_)));
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(Path::new(&file.path), desired.as_path());
        assert_eq!(file.status, file_status::ready);
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_defers_when_source_parent_unreachable() {
        // S4: offline volume — parent missing → retryable, no heal, not missing
        let db = open_db();
        let src = PathBuf::from("/idam-offline-vol-xyz/media/ABC-100.mp4");
        assert!(
            !src.parent().unwrap().exists(),
            "precondition: parent must not exist"
        );
        let file_id = db
            .insert_file(src.to_str().unwrap(), 8, None)
            .expect("insert");
        // #61: insert_file stores normalize_db_path (Windows / → \)
        let stored_path = db.get_file_by_id(file_id).unwrap().path;
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("deferred");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("retryable") && msg.contains("unreachable"),
            "expected retryable offline error got {err}"
        );
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(file.path, stored_path);
        assert_ne!(file.status, file_status::missing);
    }

    #[test]
    fn step_move_heal_ignores_idam_bak_leftover_as_destination() {
        // N2: the destination itself is a .idam-bak sidecar path
        let dir = unique_temp_dir("heal_bak");
        let src = dir.join("incoming.idam-bak");
        let payload = b"mover-bytes";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.idam-bak");
        assert!(
            path_template::is_idam_transient_path(&desired),
            "template must resolve to sidecar"
        );
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::write(&desired, payload).unwrap();
        fs::remove_file(&src).unwrap();

        let old_path = src.to_str().unwrap().to_string();
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("sidecar refused");
        assert!(
            err.to_string().to_lowercase().contains("sidecar")
                || err.to_string().to_lowercase().contains("idam"),
            "expected sidecar refuse got {err}"
        );

        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(file.path, old_path);
        assert!(
            guard
                .list_error_logs(20)
                .unwrap()
                .iter()
                .any(|e| { e.message.contains("sidecar") }),
            "ErrorLog for sidecar heal refuse"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_files_row_does_not_block_the_move_or_its_recovery() {
        for crash in [false, true] {
            let dir = unique_temp_dir("stale_occ");
            let src = dir.join("incoming.mp4");
            fs::write(&src, b"mover").unwrap();
            let db = open_db();
            let file_id = db.insert_file(src.to_str().unwrap(), 5, None).unwrap();
            db.update_metadata(&Metadata {
                file_id,
                title: Some("Demo".to_string()),
                studio: Some("StudioA".to_string()),
                release_date: Some("2024-06-01".to_string()),
                summary: None,
                cover_image: None,
                sprite_sheet_path: None,
                source_type: Some("test".to_string()),
            })
            .unwrap();
            let settings = AppSettings {
                output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
                ..AppSettings::default()
            };
            let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
            let gone = db.insert_file(desired.to_str().unwrap(), 9, None).unwrap();
            db.update_file_status(gone, file_status::missing).unwrap();

            let arc = Arc::new(Mutex::new(db));
            if crash {
                finalize_move_fault::arm_fail_after_fs_leave_pending();
                step_move(&arc, file_id, &settings, None).expect_err("injected crash");
                assert_eq!(recover_pending_moves(&arc).expect("recover"), 1);
            } else {
                let outcome = step_move(&arc, file_id, &settings, None).expect("move");
                assert_eq!(outcome, MoveStepOutcome::Moved(desired.clone()));
            }
            assert!(desired.is_file());
            let guard = arc.lock().unwrap();
            let moved = guard.get_file_by_id(file_id).unwrap().path;
            assert!(path_template::paths_equal(Path::new(&moved), &desired), "{moved}");
            assert_eq!(guard.get_file_by_id(gone).unwrap().status, file_status::missing);
            drop(guard);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// Found data used to count as organized, so the user's folders never became tags
    #[test]
    fn only_a_move_marks_a_file_organized_and_its_folders_become_tags() {
        let dir = unique_temp_dir("scraped_then_moved");
        let src = dir.join("in").join("戶外").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, b"video").unwrap();
        let db_path = dir.join("t.db");
        let open = || Database::new(db_path.to_str().unwrap()).unwrap();

        let db = open();
        let file_id = db.insert_file(src.to_str().unwrap(), 5, None).unwrap();
        db.plan_and_persist_scrape_merge(crate::database::ScrapeMergePersistRequest {
            file_id,
            scraped: crate::metadata_merge::ScrapeMergeInput {
                title: Some("Demo".into()),
                studio: Some("StudioA".into()),
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec!["found".into()],
                actors: vec![],
                proposed_source: "scraped".into(),
                source_type: "scraped".into(),
                existing_sprite: None,
            },
            source_remote: None,
            scrape_round_id: "r",
            status: file_status::ready,
        })
        .unwrap();
        assert_eq!(db.get_file_organized_at(file_id).unwrap(), None, "still where it was");
        assert!(!db.may_auto_act_on_self(file_id).unwrap(), "kept safe all the same");
        drop(db);

        let db = open();
        assert_eq!(db.get_file_organized_at(file_id).unwrap(), None, "after a restart too");
        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            organize_output_root: dir.join("out").to_str().unwrap().to_string(),
            scan_directories: vec![dir.join("in").to_str().unwrap().to_string()],
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).unwrap();
        assert!(matches!(outcome, MoveStepOutcome::Moved(_)), "{outcome:?}");
        let guard = arc.lock().unwrap();
        assert!(guard.get_file_organized_at(file_id).unwrap().is_some());
        let mut tags: Vec<_> =
            guard.get_file_tags(file_id).unwrap().into_iter().map(|t| t.name).collect();
        tags.sort();
        assert_eq!(tags, ["found", "戶外"]);
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heal_refuses_occupant_row() {
        let dir = unique_temp_dir("heal_occ");
        let src = dir.join("incoming.mp4");
        let payload = b"mover-payload-xx";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        let old_path = db.get_file_by_id(file_id).unwrap().path;
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        // Native OS separators (#61 / revert 2705a3d rendered-path workaround)
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();

        let occupant = db
            .insert_file(desired.to_str().unwrap(), payload.len() as u64, None)
            .expect("occupant");
        assert_ne!(occupant, file_id);

        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("occupant");
        assert!(
            err.to_string().contains("owned by another"),
            "expected occupant refuse got {err}"
        );
        let guard = arc.lock().unwrap();
        assert_eq!(guard.get_file_by_id(file_id).unwrap().path, old_path);
        assert!(
            guard
                .list_error_logs(20)
                .unwrap()
                .iter()
                .any(|e| { e.category == "move" && e.message.contains("owned by another") }),
            "ErrorLog on occupant refuse must use category move"
        );
        // Marked missing, but the file there may be its own, back on a reconnected drive
        guard.update_file_status(occupant, file_status::missing).unwrap();
        drop(guard);
        step_move(&arc, file_id, &settings, None).expect_err("no move of ours to finish");
        let guard = arc.lock().unwrap();
        let kept = guard.get_file_by_id(occupant).unwrap().path;
        assert!(path_template::paths_equal(Path::new(&kept), &desired), "{kept}");
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn step_move_heal_refuses_occupant_nocase() {
        // N3: find_file_occupying_path uses COLLATE NOCASE on Windows/macOS
        let dir = unique_temp_dir("heal_nocase");
        let src = dir.join("incoming.mp4");
        let payload = b"nocase-payload!!!";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        // Native OS separators — same as #61 collision occupant tests
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();

        // Occupant under differently-cased path string (same FS file on Windows)
        let alt = desired.to_string_lossy().to_uppercase();
        assert_ne!(
            alt,
            desired.to_string_lossy(),
            "precondition: case must differ"
        );
        let occ = db
            .insert_file(&alt, payload.len() as u64, None)
            .expect("occupant nocase");
        assert_ne!(occ, file_id);

        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("nocase occupant");
        assert!(
            err.to_string().contains("owned by another"),
            "expected NOCASE occupant refuse got {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_heal_with_matching_dest_and_bak_leftover_still_heals() {
        // Overwrite left a bak; dest holds our bytes → heal DB only leave bak alone
        let dir = unique_temp_dir("heal_bak_ok");
        let src = dir.join("incoming.mp4");
        let payload = b"our-moved-bytes";
        fs::write(&src, payload).unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        fs::rename(&src, &desired).unwrap();
        let bak = path_template::primary_idam_bak_path(&desired);
        fs::write(&bak, b"old-occupant").unwrap();

        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("heal");
        assert!(matches!(outcome, MoveStepOutcome::Moved(_)));

        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(Path::new(&file.path), desired.as_path());
        drop(guard);
        assert_eq!(fs::read(&desired).unwrap(), payload);
        assert!(bak.exists(), "bak leftover must remain (#59)");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_move_cleared_after_successful_finalize() {
        let dir = unique_temp_dir("pending_ok");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"payload").unwrap();
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 7, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();
        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("move");
        assert!(matches!(outcome, MoveStepOutcome::Moved(_)));
        let guard = arc.lock().unwrap();
        assert_eq!(guard.get_pending_move_to(file_id).unwrap(), None);
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            desired.as_path()
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_move_crash_before_fs_clears_on_startup_recovery() {
        // Crash point 1: pending written, FS not started — source still present
        let dir = unique_temp_dir("pending_pre_fs");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"still-here").unwrap();
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 10, None)
            .expect("insert");
        let dest = dir.join("StudioA").join("out.mp4");
        let src_id = path_template::read_fs_file_id(&src)
            .unwrap()
            .expect("src id");
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), Some(src_id))
            .expect("pending");
        let arc = Arc::new(Mutex::new(db));
        let n = recover_pending_moves(&arc).expect("recover");
        assert_eq!(n, 1);
        let guard = arc.lock().unwrap();
        assert_eq!(guard.get_pending_move_to(file_id).unwrap(), None);
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            src.as_path()
        );
        assert!(src.exists());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovery_removes_the_half_copy_of_an_interrupted_move() {
        let dir = unique_temp_dir("pending_mid_copy");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"whole-video").unwrap();
        let dest = dir.join("StudioA").join("out.mp4");
        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 11, None).expect("insert");
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), None).expect("pending");
        path_template::copy_fault::arm_crash_mid_copy();
        path_template::move_file_via_copy(&src, &dest).expect_err("crash");
        // Another move's temp file beside it is not ours to delete
        let other = dest.with_file_name(".idam-tmp-1-2");
        fs::write(&other, b"x").unwrap();

        let arc = Arc::new(Mutex::new(db));
        assert_eq!(recover_pending_moves(&arc).expect("recover"), 1);
        let left: Vec<_> = fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(left, vec![other]);
        assert_eq!(fs::read(&src).unwrap(), b"whole-video");
        assert_eq!(arc.lock().unwrap().get_pending_move_to(file_id).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The drive went away while the source was deleted: the copy may be the only file left
    #[cfg(unix)]
    #[test]
    fn a_copy_stays_and_is_recovered_when_the_source_cannot_be_checked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_temp_dir("source_unknown");
        let drive = dir.join("drive");
        fs::create_dir_all(&drive).unwrap();
        let (src, dest) = (drive.join("a.mp4"), dir.join("lib").join("a.mp4"));
        fs::write(&src, b"whole-video").unwrap();
        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 11, None).expect("insert");
        let db = Arc::new(Mutex::new(db));
        let (gone, offline) = (src.clone(), drive.clone());
        path_template::copy_fault::arm_copy(move || {
            fs::remove_file(gone).unwrap();
            fs::set_permissions(offline, fs::Permissions::from_mode(0o000)).unwrap();
        });
        let moved = finalize_move(&db, file_id, &src, &dest, None);
        fs::set_permissions(&drive, fs::Permissions::from_mode(0o755)).unwrap();
        moved.unwrap_err();
        assert_eq!(fs::read(&dest).unwrap(), b"whole-video");
        {
            let guard = db.lock().unwrap();
            assert!(guard.get_pending_move_to(file_id).unwrap().is_some());
            // This test has one drive only; between two, file ids do not compare
            guard.set_pending_move_to(file_id, dest.to_str().unwrap(), None).unwrap();
        }
        assert_eq!(recover_pending_moves(&db).unwrap(), 1);
        let path = db.lock().unwrap().get_file_by_id(file_id).unwrap().path;
        assert!(path_template::paths_equal(Path::new(&path), &dest));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Nothing removes the copy later: the error log has to name it
    #[cfg(unix)]
    #[test]
    fn a_copy_left_on_a_lost_drive_is_logged() {
        let dir = unique_temp_dir("copy_left");
        let (src, lib) = (dir.join("a.mp4"), dir.join("lib"));
        let (drive, away) = (dir.join("volume"), dir.join("away"));
        fs::write(&src, b"whole-video").unwrap();
        fs::create_dir_all(&drive).unwrap();
        std::os::unix::fs::symlink(&drive, &lib).unwrap();
        let db = open_db();
        let id = db.insert_file(src.to_str().unwrap(), 11, None).unwrap();
        let db = Arc::new(Mutex::new(db));
        let (from, to) = (drive.clone(), away.clone());
        path_template::copy_fault::arm_copy(move || fs::rename(from, to).unwrap());
        finalize_move(&db, id, &src, &lib.join("a.mp4"), None).unwrap_err();
        assert!(src.is_file());
        fs::rename(&away, &drive).unwrap();
        let left = fs::read_dir(&lib).unwrap().next().expect("the copy").unwrap().path();
        let logged = |path: &Path| {
            let logs = db.lock().unwrap().list_error_logs(10).unwrap();
            logs.iter().any(|l| l.path.as_deref() == path.to_str())
        };
        assert!(logged(&left));
        assert_eq!(db.lock().unwrap().get_pending_move_to(id).unwrap(), None);

        // A copy that was removed is not worth a line
        fs::remove_file(&left).unwrap();
        let other = dir.join("other");
        let taken = other.join("a.mp4");
        path_template::copy_fault::arm_copy(move || fs::write(taken, b"x").unwrap());
        let before = db.lock().unwrap().list_error_logs(10).unwrap().len();
        finalize_move(&db, id, &src, &other.join("a.mp4"), None).unwrap_err();
        assert_eq!(db.lock().unwrap().list_error_logs(10).unwrap().len(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The entry at the new place is of a video that was deleted without a scan since
    #[test]
    fn a_recovered_video_does_not_go_to_the_entry_of_another_one() {
        for (size, phash, same) in [
            (5, None, false),
            (11, Some("00000000000000ff"), false),
            (11, None, true),
            (11, Some("0000000000000001"), true),
        ] {
            let dir = unique_temp_dir("other_entry");
            let (src, dest) = (dir.join("gone.mp4"), dir.join("a.mp4"));
            fs::write(&dest, b"whole-video").unwrap();
            let db = open_db();
            let mine = Some("0000000000000001".to_string());
            let id = db.insert_file(src.to_str().unwrap(), 11, mine).unwrap();
            db.set_file_rating(id, Some(4)).unwrap();
            let phash = phash.map(str::to_string);
            let owner = db.insert_file(dest.to_str().unwrap(), size, phash).unwrap();
            db.set_file_rating(owner, Some(2)).unwrap();
            db.set_pending_move_to(id, dest.to_str().unwrap(), None).unwrap();
            let db = Arc::new(Mutex::new(db));
            heal_identity_override::arm_dest_phash("0000000000000001");
            let recovered = recover_pending_moves(&db);
            heal_identity_override::clear();
            assert_eq!(recovered.unwrap(), 1);
            let guard = db.lock().unwrap();
            let row = |id| guard.get_file_by_id(id).unwrap();
            let (at_dest, missing) = if same { (owner, id) } else { (id, owner) };
            assert!(path_template::paths_equal(Path::new(&row(at_dest).path), &dest));
            assert_eq!(row(at_dest).status, file_status::ready, "{size} {same}");
            assert_eq!(row(missing).status, file_status::missing, "{size} {same}");
            let rating = |id| guard.get_file_personal_snapshot(id).unwrap().unwrap().rating;
            assert_eq!((rating(id), rating(owner)), (Some(4), Some(2)));
            assert_eq!(guard.get_pending_move_to(id).unwrap(), None);
            drop(guard);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// The drives got each other's number at the restart. /dev is another drive than the temp folder
    #[cfg(unix)]
    #[test]
    fn a_finished_move_between_drives_is_recovered_when_their_numbers_changed() {
        let dir = unique_temp_dir("swapped");
        let dest = dir.join("a.mp4");
        fs::write(&dest, b"whole-video").unwrap();
        let other = dir.join("b.mp4");
        fs::write(&other, b"x").unwrap();
        let stored = path_template::read_fs_file_id(&other).unwrap();
        for (src, moved) in [(dir.join("gone.mp4"), 0), (PathBuf::from("/dev/idam-gone.mp4"), 1)] {
            let db = open_db();
            let id = db.insert_file(src.to_str().unwrap(), 11, None).unwrap();
            db.set_pending_move_to(id, dest.to_str().unwrap(), stored).unwrap();
            let db = Arc::new(Mutex::new(db));
            assert_eq!(recover_pending_moves(&db).unwrap(), moved, "{}", src.display());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Crash after the occupant became `.idam-bak`, before the new file was in place
    fn recover_with_only_a_backup(label: &str, overwrite: bool) -> (PathBuf, PathBuf) {
        let dir = unique_temp_dir(label);
        let src = dir.join("incoming.mp4");
        let dest = dir.join("Demo.mp4");
        let bak = path_template::primary_idam_bak_path(&dest);
        fs::write(&src, b"new").unwrap();
        fs::write(&bak, b"old").unwrap();
        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 3, None).expect("insert");
        if overwrite {
            db.mark_path_collision_atomic(file_id, dest.to_str().unwrap(), None).expect("mark");
        }
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), None).expect("pending");
        let arc = Arc::new(Mutex::new(db));
        assert_eq!(recover_pending_moves(&arc).expect("recover"), 1);
        assert_eq!(fs::read(&src).unwrap(), b"new");
        (dest, bak)
    }

    #[test]
    fn recovery_puts_the_original_back_after_an_interrupted_overwrite() {
        let (dest, bak) = recover_with_only_a_backup("bak_restore", true);
        assert_eq!(fs::read(&dest).expect("original is back"), b"old");
        assert!(!bak.exists());
        let _ = fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn recovery_of_a_plain_move_leaves_old_backups_alone() {
        let (dest, bak) = recover_with_only_a_backup("bak_keep", false);
        assert!(!dest.exists());
        assert_eq!(fs::read(&bak).unwrap(), b"old");
        let _ = fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn pending_move_crash_after_fs_completes_on_startup_recovery() {
        // Crash point 2: FS done, DB path not updated — pending drives completion
        let dir = unique_temp_dir("pending_post_fs");
        let src = dir.join("ABC-100.mp4");
        let payload = b"moved-via-pending";
        fs::write(&src, payload).unwrap();
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), payload.len() as u64, None)
            .expect("insert");
        let dest = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::rename(&src, &dest).unwrap();
        fs::write(dir.join("ABC-100.zh.srt"), "text").unwrap();
        let dest_id = path_template::read_fs_file_id(&dest)
            .unwrap()
            .expect("dest id");
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), Some(dest_id))
            .expect("pending");
        // Pending + size/phash both required (B1); fs id matches after same-volume rename
        let arc = Arc::new(Mutex::new(db));
        let n = recover_pending_moves(&arc).expect("recover");
        assert_eq!(n, 1);
        let guard = arc.lock().unwrap();
        assert_eq!(guard.get_pending_move_to(file_id).unwrap(), None);
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            dest.as_path()
        );
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(dest.with_file_name("2024-06-01_Demo.zh.srt").exists());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The user can resolve a card, or a scan can flag the file, while the preview is made
    #[test]
    fn a_finished_preview_keeps_a_newer_status() {
        use file_status::{missing, path_collision, processing, ready, scrape_failed};
        for (before, meanwhile, after) in [
            (ready, processing, ready),
            (scrape_failed, processing, scrape_failed),
            (path_collision, path_collision, path_collision),
            (missing, missing, ready),
            (path_collision, ready, ready),
            (ready, path_collision, path_collision),
            (scrape_failed, missing, missing),
        ] {
            let db = open_db();
            let id = db.insert_file("/tmp/idam-newer-status.mp4", 1, None).unwrap();
            db.update_file_status(id, meanwhile).unwrap();
            restore_status_after_preview(&db, id, before, file_status::after_transient_work(before))
                .unwrap();
            let now = db.get_file_by_id(id).unwrap().status;
            assert_eq!(now, after, "{before}, meanwhile {meanwhile}");
        }
    }

    #[test]
    fn pending_move_absent_after_db_commit_is_noop() {
        // Crash point 3: commit already cleared pending — recovery finds nothing
        let dir = unique_temp_dir("pending_post_commit");
        let dest = dir.join("done.mp4");
        fs::write(&dest, b"x").unwrap();
        let db = open_db();
        let file_id = db
            .insert_file(dest.to_str().unwrap(), 1, None)
            .expect("insert");
        assert_eq!(db.get_pending_move_to(file_id).unwrap(), None);
        let arc = Arc::new(Mutex::new(db));
        let n = recover_pending_moves(&arc).expect("recover");
        assert_eq!(n, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_move_recovery_refuses_size_mismatch() {
        // B1 deterministic: recover_pending_moves must refuse when dest size ≠ DB size.
        // (Unlocked growing_file alone does not prove this recovery path.)
        let dir = unique_temp_dir("pending_size_refuse");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("StudioA").join("Demo.mp4");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&src, b"recorded").unwrap(); // 8 bytes in DB
        fs::write(&dest, b"DIFFERENT-SIZE-PAYLOAD").unwrap();
        let dest_id = path_template::read_fs_file_id(&dest)
            .unwrap()
            .expect("dest id");
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 8, None)
            .expect("insert");
        fs::remove_file(&src).unwrap();
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), Some(dest_id))
            .expect("pending");
        let arc = Arc::new(Mutex::new(db));
        let n = recover_pending_moves(&arc).expect("recover");
        assert_eq!(n, 0, "must not commit when size mismatches");
        let guard = arc.lock().unwrap();
        assert!(
            guard.get_pending_move_to(file_id).unwrap().is_some(),
            "pending kept on size refuse"
        );
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            src.as_path(),
            "path unchanged on refuse"
        );
        assert!(
            guard.list_error_logs(20).unwrap().iter().any(|e| {
                e.message.contains("size/phash") || e.message.contains("keeping pending")
            }),
            "ErrorLog on size mismatch refuse"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_refuses_heal_when_pending_matches_but_size_mismatches() {
        // B1: pending matches but size differs → refuse and keep pending (does not heal)
        let dir = unique_temp_dir("pending_over_identity");
        let src = dir.join("ABC-100.mp4");
        fs::write(&src, b"original").unwrap();
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 8, None)
            .expect("insert");
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Demo".to_string()),
            studio: Some("StudioA".to_string()),
            release_date: Some("2024-06-01".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".to_string()),
        })
        .unwrap();
        let settings = AppSettings {
            output_template: "{{studio}}/{{date}}_{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let desired = dir.join("StudioA").join("2024-06-01_Demo.mp4");
        fs::create_dir_all(desired.parent().unwrap()).unwrap();
        // Dest size != DB size
        fs::write(&desired, b"DIFFERENT-SIZE-PAYLOAD").unwrap();
        let desired_id = path_template::read_fs_file_id(&desired)
            .unwrap()
            .expect("id");
        fs::remove_file(&src).unwrap();
        db.set_pending_move_to(file_id, desired.to_str().unwrap(), Some(desired_id))
            .expect("pending");
        let arc = Arc::new(Mutex::new(db));
        let err = step_move(&arc, file_id, &settings, None).expect_err("must refuse");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("pending") || msg.contains("does not match") || msg.contains("refused"),
            "expected pending+identity refuse got {err}"
        );
        let guard = arc.lock().unwrap();
        assert!(
            guard.get_pending_move_to(file_id).unwrap().is_some(),
            "pending must be kept when size/phash disagree"
        );
        assert_eq!(
            Path::new(&guard.get_file_by_id(file_id).unwrap().path),
            src.as_path(),
            "path must not be updated on refuse"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_move_refuses_exact_duplicate_different_fs_id() {
        // S3: identical content at dest but different inode → refuse, keep pending
        let dir = unique_temp_dir("pending_exact_dup_fs");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("StudioA").join("Demo.mp4");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let same = b"identical-payload-bytes";
        fs::write(&src, same).unwrap();
        fs::write(&dest, same).unwrap(); // different file, same bytes
        let src_id = path_template::read_fs_file_id(&src).unwrap().expect("src");
        let dest_id = path_template::read_fs_file_id(&dest)
            .unwrap()
            .expect("dest");
        assert_ne!(src_id, dest_id, "precondition: distinct files");
        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), same.len() as u64, None)
            .expect("insert");
        fs::remove_file(&src).unwrap(); // simulate source gone without move
        db.set_pending_move_to(file_id, dest.to_str().unwrap(), Some(src_id))
            .expect("pending");
        let arc = Arc::new(Mutex::new(db));
        let n = recover_pending_moves(&arc).expect("recover");
        assert_eq!(n, 0, "must not complete onto a different file");
        let guard = arc.lock().unwrap();
        assert!(guard.get_pending_move_to(file_id).unwrap().is_some());
        assert!(
            guard
                .list_error_logs(20)
                .unwrap()
                .iter()
                .any(|e| { e.message.contains("fs id") || e.message.contains("keeping pending") }),
            "ErrorLog on fs id mismatch"
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scrape_failure_without_metadata_leaves_file_in_place() {
        // Documented ordering scrape then move then preview even when scrape fails
        // The move step still runs but has nothing to name the file with
        let dir = unique_temp_dir("iso");
        let src = dir.join("XYZ-777.mp4");
        fs::write(&src, b"x").unwrap();

        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 1, None).unwrap();
        // Simulate scrape_failed with no metadata
        db.update_file_status(file_id, file_status::scrape_failed)
            .unwrap();

        let settings = AppSettings {
            output_template: "organized/{{number}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let arc = Arc::new(Mutex::new(db));
        let outcome = step_move(&arc, file_id, &settings, None).expect("move step");
        assert!(
            matches!(outcome, MoveStepOutcome::Unchanged),
            "got {outcome:?}"
        );
        assert!(src.is_file(), "file without metadata must stay in place");
        let guard = arc.lock().unwrap();
        assert_eq!(
            guard.get_file_by_id(file_id).unwrap().status,
            file_status::scrape_failed
        );
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn template_context_drives_render_used_by_move() {
        let ctx = TemplateContext::from_metadata(
            Path::new("/watch/ABC-1.mp4"),
            Some("Stu"),
            Some("2021-01-01"),
            Some("Title"),
            Some("Actor"),
            &[],
        );
        let dest = render_output_path(
            "{{studio}}/{{actor}}/{{number}}_{{title}}.{{ext}}",
            &ctx,
            Path::new("/library"),
        )
        .unwrap();
        assert_eq!(dest, PathBuf::from("/library/Stu/Actor/ABC-1_Title.mp4"));
    }

    #[test]
    fn move_under_watch_suppresses_destination_and_skips_rescrape() {
        // Regression: relative template landing inside the watch tree must not
        // re-run scrape (which could wipe ready → scrape_failed)
        let watch = unique_temp_dir("watch_loop");
        let src = watch.join("ABC-200.mp4");
        fs::write(&src, b"video").unwrap();

        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 5, None).unwrap();
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Kept".to_string()),
            studio: Some("StudioLoop".to_string()),
            release_date: Some("2024-02-02".to_string()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: Some("/tmp/sprite.vtt".to_string()),
            source_type: Some("scraped_avdc".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let suppressions = PathSuppression::new(std::time::Duration::from_secs(60));
        let arc = Arc::new(Mutex::new(db));

        let outcome = step_move(&arc, file_id, &settings, Some(&suppressions)).expect("move");
        let MoveStepOutcome::Moved(moved) = outcome else {
            panic!("expected Moved got {outcome:?}");
        };
        assert!(moved.starts_with(&watch));
        assert!(suppressions.is_suppressed(&moved));

        let guard = arc.lock().unwrap();
        assert!(is_already_scraped(&guard, file_id).unwrap());
        let softened = options_for_existing_file(
            &guard,
            file_id,
            &PipelineOptions::default(),
            Some(&settings),
        )
        .unwrap();
        assert!(
            !softened.enable_scrape,
            "re-ingest must not re-scrape organized file"
        );
        assert!(
            !softened.enable_preview,
            "sprite already present so preview skipped"
        );
        assert!(
            !softened.enable_move,
            "already at template destination so move skipped"
        );
        assert_eq!(
            guard.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );
        drop(guard);
        let _ = fs::remove_dir_all(&watch);
    }

    #[test]
    fn options_for_existing_file_keeps_scrape_failed_from_rescrape() {
        let db = open_db();
        let file_id = db
            .insert_file("/tmp/idam-already-failed.mp4", 1, None)
            .unwrap();
        db.update_file_status(file_id, file_status::scrape_failed)
            .unwrap();
        let softened =
            options_for_existing_file(&db, file_id, &PipelineOptions::default(), None).unwrap();
        assert!(!softened.enable_scrape);
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::scrape_failed
        );
    }

    #[test]
    fn is_already_scraped_true_when_scrape_choice_pending() {
        use crate::theporndb::ScrapeCandidate;
        let db = open_db();
        let file_id = db
            .insert_file("/tmp/idam-choice-pending.mp4", 1, None)
            .unwrap();
        assert!(!is_already_scraped(&db, file_id).unwrap());
        db.park_scrape_choice_pending(
            file_id,
            "theporndb",
            &[ScrapeCandidate {
                source_id: "scenes/7".into(),
                title: Some("Pick".into()),
                date: None,
                studio: None,
                performers: vec![],
                thumbnail_url: None,
                kind: "scenes".into(),
                summary: None,
                tags: vec![],
            }],
        )
        .unwrap();
        assert!(
            is_already_scraped(&db, file_id).unwrap(),
            "parked multi-match must block auto re-scrape"
        );
        let softened =
            options_for_existing_file(&db, file_id, &PipelineOptions::default(), None).unwrap();
        assert!(!softened.enable_scrape);
        assert_eq!(
            db.get_file_by_id(file_id).unwrap().status,
            file_status::ready
        );
    }

    /// The sources would answer the same, and the move would follow the wrong match
    #[test]
    fn organizing_does_not_repeat_a_scrape_the_user_undid() {
        let db = open_db();
        let file_id = db.insert_file("/tmp/idam-undone-scrape.mp4", 1, None).unwrap();
        let scrape = |title: &str| {
            let scraped = crate::metadata_merge::ScrapeMergeInput {
                title: Some(title.into()),
                studio: None,
                release_date: None,
                summary: None,
                cover_image: None,
                tags: vec![],
                actors: vec![],
                proposed_source: "stashdb".into(),
                source_type: "scraped_stashdb".into(),
                existing_sprite: None,
            };
            db.plan_and_persist_scrape_merge(crate::database::ScrapeMergePersistRequest {
                file_id,
                scraped,
                source_remote: Some(("stashdb", "id")),
                scrape_round_id: title,
                status: file_status::ready,
            })
            .unwrap()
            .change_batch_id
            .unwrap()
        };
        let scrapes = |base: PipelineOptions| {
            options_for_existing_file(&db, file_id, &base, None).unwrap().enable_scrape
        };
        let organize = PipelineOptions::default;
        let scrape_only = || PipelineOptions { enable_move: false, ..organize() };
        assert!(scrapes(organize()));

        db.undo_metadata_change_batch(scrape("Wrong")).unwrap();
        assert!(!scrapes(organize()));
        assert!(scrapes(scrape_only()), "the user can still ask for it");
    }

    #[test]
    fn options_disables_move_when_already_at_destination() {
        let dir = unique_temp_dir("already_dest");
        let studio = dir.join("StudioX");
        fs::create_dir_all(&studio).unwrap();
        let dest = studio.join("Title.mp4");
        fs::write(&dest, b"data").unwrap();

        let db = open_db();
        let file_id = db.insert_file(dest.to_str().unwrap(), 4, None).unwrap();
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Title".to_string()),
            studio: Some("StudioX".to_string()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: Some("/tmp/s.vtt".to_string()),
            source_type: Some("scraped_avdc".to_string()),
        })
        .unwrap();

        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            ..AppSettings::default()
        };
        let softened =
            options_for_existing_file(&db, file_id, &PipelineOptions::default(), Some(&settings))
                .unwrap();
        assert!(softened.is_noop(), "fully organized file must be noop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_move_db_update_failure_rolls_file_back() {
        let dir = unique_temp_dir("db_rb");
        let src = dir.join("keep.mp4");
        fs::write(&src, b"data").unwrap();
        let dest = dir.join("StudioX").join("Title.mp4");

        // Perform move then rollback as step_move does on DB failure
        path_template::move_file(&src, &dest).unwrap();
        assert!(!src.exists());
        rollback_move(&dest, &src).unwrap();
        assert!(src.exists());
        assert!(!dest.exists());
        assert_eq!(fs::read(&src).unwrap(), b"data");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalize_move_refuses_overwrite_when_dest_appears_after_check() {
        // #92: simulate TOCTOU after destination_collides unlock — dest already exists
        let dir = unique_temp_dir("fin_noreplace");
        let src = dir.join("incoming.mp4");
        let dest = dir.join("StudioA").join("Demo.mp4");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&src, b"new-bytes").unwrap();
        fs::write(&dest, b"keep-me").unwrap();

        let db = open_db();
        let file_id = db
            .insert_file(src.to_str().unwrap(), 9, None)
            .expect("insert");
        let arc = Arc::new(Mutex::new(db));

        let err = finalize_move(&arc, file_id, &src, &dest, None).expect_err("must refuse");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("already exists") || msg.contains("refusing to overwrite"),
            "unexpected error: {msg}"
        );
        assert!(src.exists(), "source must remain");
        assert_eq!(fs::read(&dest).unwrap(), b"keep-me");
        let guard = arc.lock().unwrap();
        let file = guard.get_file_by_id(file_id).unwrap();
        assert_eq!(Path::new(&file.path), src.as_path());
        assert!(
            guard.get_pending_move_to(file_id).unwrap().is_none(),
            "pending must clear after pre-FS refusal"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_database_is_free_while_a_move_looks_at_the_disk() {
        let dir = unique_temp_dir("move_lock");
        let src = dir.join("in.mp4");
        fs::write(&src, b"data").unwrap();
        let db = open_db();
        let file_id = db.insert_file(src.to_str().unwrap(), 4, None).unwrap();
        db.update_metadata(&Metadata {
            file_id,
            title: Some("Title".to_string()),
            studio: Some("studiox".to_string()),
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .unwrap();
        let out = dir.join("out");
        fs::create_dir_all(out.join("StudioX")).unwrap();
        let settings = AppSettings {
            output_template: "{{studio}}/{{title}}.{{ext}}".to_string(),
            organize_output_root: out.to_string_lossy().into_owned(),
            ..AppSettings::default()
        };
        let db = Arc::new(Mutex::new(db));
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let (count, seen) = (std::rc::Rc::clone(&asked), Arc::clone(&db));
        let moved = crate::file_open::disk_hook::during(
            move || {
                assert!(seen.try_lock().is_ok(), "locked while asking the disk");
                count.set(count.get() + 1);
            },
            || step_move(&db, file_id, &settings, None).expect("move"),
        );
        assert_eq!(moved, MoveStepOutcome::Moved(out.join("StudioX").join("Title.mp4")));
        // The rest compares the two paths: organized already, the same, the destination taken
        assert_eq!(asked.get(), 3 + 3, "exclude rules, video, output folder once");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_database_is_free_while_a_numbered_name_is_checked() {
        let dir = unique_temp_dir("numbered_lock");
        let src = dir.join("Title_2.mp4");
        fs::write(&src, b"data").unwrap();
        let db = open_db();
        let id = db.insert_file(src.to_str().unwrap(), 4, None).unwrap();
        db.update_metadata(&Metadata {
            file_id: id,
            title: Some("Title".to_string()),
            studio: None,
            release_date: None,
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: None,
        })
        .unwrap();
        // The same folder in another spelling, so comparing it needs the disk
        fs::create_dir_all(dir.join("sub")).unwrap();
        let settings = AppSettings {
            output_template: "{{title}}.{{ext}}".to_string(),
            organize_output_root: dir.join("sub").join("..").to_string_lossy().into_owned(),
            ..AppSettings::default()
        };
        let db = Arc::new(Mutex::new(db));
        let seen = Arc::clone(&db);
        let organized = crate::file_open::disk_hook::during(
            move || assert!(seen.try_lock().is_ok(), "locked while asking the disk"),
            || {
                let mut names = StudioNames::default();
                destination_equals_source(&db, id, &settings, &mut names).unwrap()
            },
        );
        assert!(!organized, "nobody chose this name");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_scrape_with_an_answer_marks_the_file_failed() {
        let db = open_db();
        let scrape = |name: &str, before: &str, source: Option<&str>, no_answer: bool| {
            let id = db.insert_file(name, 1, None).unwrap();
            if let Some(source) = source {
                db.update_metadata(&Metadata {
                    file_id: id,
                    title: Some("Title".to_string()),
                    studio: None,
                    release_date: None,
                    summary: None,
                    cover_image: None,
                    sprite_sheet_path: None,
                    source_type: Some(source.to_string()),
                })
                .unwrap();
            }
            db.update_file_status(id, before).unwrap();
            db.update_file_status(id, file_status::processing).unwrap();
            let error = ScrapeFailed::for_test(no_answer).into();
            settle_failed_scrape(&db, id, before, &error).unwrap();
            db.get_file_by_id(id).unwrap().status
        };
        let (ready, failed) = (file_status::ready, file_status::scrape_failed);
        assert_eq!(scrape("/a.mp4", ready, None, false), failed);
        assert_eq!(scrape("/b.mp4", ready, None, true), ready);
        assert_eq!(scrape("/c.mp4", failed, None, true), failed);
        // It has its details already, so it is not a file without a match
        assert_eq!(scrape("/d.mp4", ready, Some("scraped_avdc"), false), ready);

        // A file that went missing during the scrape stays missing
        let id = db.insert_file("/e.mp4", 1, None).unwrap();
        db.update_file_status(id, file_status::missing).unwrap();
        let error = ScrapeFailed::for_test(true).into();
        settle_failed_scrape(&db, id, ready, &error).unwrap();
        assert_eq!(db.get_file_by_id(id).unwrap().status, file_status::missing);
    }
}
