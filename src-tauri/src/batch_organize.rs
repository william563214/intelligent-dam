//! #73 batch organize preview → confirm execute → one-click undo
//!
//! Concept only (peach-mitao/peach AGPL-3.0) — implemented in Rust on top of
//! schema v7 `pending_move_to` crash recovery. Preview is read-only.

use crate::database::{
    Database, NewOrganizeBatchItem, OrganizeBatch, OrganizeBatchItem, OrganizedAtWrite,
    MAX_ORGANIZE_UNDO_ATTEMPTS,
};
use crate::file_status;
use crate::folder_tags;
use crate::moving::{self, Work};
use crate::path_suppression::PathSuppression;
use crate::path_template::{self, TemplateContext};
use crate::pipeline::{self, dest_matches_mover_identity};
use crate::settings::AppSettings;
use crate::studio_fold::{resolve_studio_display_name, StudioNames};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const OUTCOME_MOVE: &str = "move";
const OUTCOME_NOOP: &str = "noop";
const OUTCOME_COLLISION: &str = "collision";
const OUTCOME_MISSING: &str = "missing";
const OUTCOME_ERROR: &str = "error";
const OUTCOME_BLOCKED: &str = "blocked";

/// One row in a read-only organize preview
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizePreviewItem {
    pub file_id: i64,
    pub src_path: String,
    pub dst_path: String,
    pub size: u64,
    pub phash: Option<String>,
    /// move | noop | collision | missing | blocked | error
    pub outcome: String,
    pub detail: Option<String>,
    pub occupant_file_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizePreviewResult {
    pub items: Vec<OrganizePreviewItem>,
    pub move_count: usize,
    pub skip_count: usize,
}

/// Confirmed plan entry from a prior preview (file_id + previewed dst)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeExecutePlanItem {
    pub file_id: i64,
    pub dst_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeExecuteResult {
    pub batch_id: i64,
    pub moved: usize,
    pub skipped: usize,
    /// Includes `unfinished`
    pub failed: usize,
    /// Both files stayed because the result is unknown; the next start finishes these
    pub unfinished: usize,
    pub plan_changed: usize,
    pub items: Vec<OrganizeBatchItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeUndoResult {
    pub batch_id: i64,
    pub undone: usize,
    pub refused: usize,
    /// True when any refused item can be retried via undo again
    pub can_retry: bool,
    pub hint: Option<String>,
    pub batch: OrganizeBatch,
    pub items: Vec<OrganizeBatchItem>,
}

/// Drop file ids that sit under organize exclude paths (#124 / #126 N5)
///
/// Uses one batch path lookup instead of per-id `get_file_by_id`. Ids whose
/// Files row is missing are kept (fail-open) so callers can surface a clearer
/// missing/error outcome instead of silently dropping them.
///
/// Asks the disk about every file, without the database lock.
pub fn filter_organize_file_ids(
    db: &Mutex<Database>,
    settings: &AppSettings,
    file_ids: Vec<i64>,
) -> Result<Vec<i64>> {
    if file_ids.is_empty() || settings.organize_exclude_paths.is_empty() {
        return Ok(file_ids);
    }
    // Resolve exclude roots once for the whole batch (#126 nit)
    let exclude_roots = path_template::prepare_path_roots(&settings.organize_exclude_paths);
    let paths = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?
        .get_file_paths_by_ids(&file_ids)
        .context("load file paths for organize exclude filter")?;
    let mut filtered = Vec::with_capacity(file_ids.len());
    for id in file_ids {
        match paths.get(&id) {
            Some(path) if path_template::path_is_under_any_prepared(path, &exclude_roots) => {}
            // Fail-open: keep ids with no Files row so preview/enqueue can
            // report missing/error rather than hide the id (#126 N6)
            _ => filtered.push(id),
        }
    }
    Ok(filtered)
}

/// Read-only preview of template moves for the given file ids (or all organizable)
pub fn preview_batch_organize(
    db: &Arc<Mutex<Database>>,
    settings: &AppSettings,
    file_ids: Option<Vec<i64>>,
) -> Result<OrganizePreviewResult> {
    let template = settings.output_template.trim();
    if template.is_empty() {
        anyhow::bail!("output_template is empty");
    }

    let mut names = StudioNames::default();
    let raw = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        // #128 shared studio folder spelling for the whole batch
        let studio_canon = guard.studio_canonical_map()?;
        names.library(|| studio_canon);
        match file_ids {
            Some(ids) if !ids.is_empty() => ids,
            _ => guard.list_organizable_file_ids()?,
        }
    };
    // #124 exclude paths never enter preview
    let ids = filter_organize_file_ids(db, settings, raw)?;

    let mut batch_studio: HashMap<String, String> = HashMap::new();
    let mut items = Vec::with_capacity(ids.len());
    for file_id in ids {
        items.push(preview_one(
            db,
            settings,
            file_id,
            &mut names,
            &mut batch_studio,
        )?);
    }
    dedupe_batch_destinations(&mut items);
    let move_count = items.iter().filter(|i| i.outcome == OUTCOME_MOVE).count();
    let skip_count = items.len().saturating_sub(move_count);
    Ok(OrganizePreviewResult {
        items,
        move_count,
        skip_count,
    })
}

/// Within one preview batch, only the first file may claim a normalized destination
fn dedupe_batch_destinations(items: &mut [OrganizePreviewItem]) {
    let mut claimed: HashMap<String, i64> = HashMap::new();
    for item in items.iter_mut() {
        if item.outcome != OUTCOME_MOVE {
            continue;
        }
        if item.dst_path.trim().is_empty() {
            continue;
        }
        let key = path_template::normalize_db_path(&item.dst_path);
        if let Some(&first_id) = claimed.get(&key) {
            item.outcome = OUTCOME_COLLISION.to_string();
            item.detail = Some(format!(
                "batch destination already claimed by file_id={first_id}"
            ));
            item.occupant_file_id = Some(first_id);
        } else {
            claimed.insert(key, item.file_id);
        }
    }
}

fn unknown_src_placeholder(file_id: i64) -> String {
    format!("(unknown file_id={file_id})")
}

/// Keep first plan per file_id
fn dedupe_plans(plans: Vec<OrganizeExecutePlanItem>) -> Vec<OrganizeExecutePlanItem> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(plans.len());
    for plan in plans {
        if seen.insert(plan.file_id) {
            out.push(plan);
        }
    }
    out
}

/// Asks the disk without the database lock
fn preview_one(
    db: &Arc<Mutex<Database>>,
    settings: &AppSettings,
    file_id: i64,
    names: &mut StudioNames,
    batch_studio: &mut HashMap<String, String>,
) -> Result<OrganizePreviewItem> {
    let lock = || {
        db.lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))
    };
    let found = lock()?.get_file_by_id(file_id);
    let file = match found {
        Ok(f) => f,
        Err(e) => {
            return Ok(OrganizePreviewItem {
                file_id,
                src_path: unknown_src_placeholder(file_id),
                dst_path: unknown_src_placeholder(file_id),
                size: 0,
                phash: None,
                outcome: OUTCOME_ERROR.to_string(),
                detail: Some(e.to_string()),
                occupant_file_id: None,
            });
        }
    };

    if file_status::blocks_auto_pipeline(&file.status) {
        return Ok(OrganizePreviewItem {
            file_id,
            src_path: file.path.clone(),
            dst_path: file.path.clone(),
            size: file.size,
            phash: file.phash.clone(),
            outcome: OUTCOME_BLOCKED.to_string(),
            detail: Some(format!("status={}", file.status)),
            occupant_file_id: None,
        });
    }

    let source = PathBuf::from(&file.path);
    crate::file_open::asking_disk();
    if !source.is_file() {
        return Ok(OrganizePreviewItem {
            file_id,
            src_path: file.path.clone(),
            dst_path: file.path.clone(),
            size: file.size,
            phash: file.phash.clone(),
            outcome: OUTCOME_MISSING.to_string(),
            detail: Some("source file missing on disk".into()),
            occupant_file_id: None,
        });
    }

    let meta = lock()?.get_metadata(file_id)?;
    let keep = |outcome: &str, detail: String| OrganizePreviewItem {
        file_id,
        src_path: file.path.clone(),
        dst_path: file.path.clone(),
        size: file.size,
        phash: file.phash.clone(),
        outcome: outcome.to_string(),
        detail: Some(detail),
        occupant_file_id: None,
    };
    if pipeline::lacks_organize_metadata(meta.as_ref()) {
        return Ok(keep(OUTCOME_BLOCKED, "尚無刮削資料，保留原位".into()));
    }
    match pipeline::destination_equals_source(db, file_id, settings, names) {
        Ok(true) => return Ok(keep(OUTCOME_NOOP, "already at template path".into())),
        Ok(false) => {}
        Err(e) => return Ok(keep(OUTCOME_ERROR, format!("{e:#}"))),
    }
    let tags = lock()?.get_file_tags(file_id).unwrap_or_default();
    let first_actor = tags
        .iter()
        .find(|t| t.category.as_deref() == Some("Actor"))
        .map(|t| t.name.as_str());
    // #124 relative templates join organize_output_root when configured
    let base_dir = settings.organize_base_dir_for(&source);
    // #128 fold studio folder spelling (disk → DB → batch first)
    let studio_resolved = resolve_studio_display_name(
        meta.as_ref().and_then(|m| m.studio.as_deref()),
        &base_dir,
        names,
        batch_studio,
    );
    let ctx = TemplateContext::from_metadata(
        &source,
        studio_resolved.as_deref(),
        meta.as_ref().and_then(|m| m.release_date.as_deref()),
        meta.as_ref().and_then(|m| m.title.as_deref()),
        first_actor,
        &settings.number_rules,
    );

    let desired = match pipeline::template_destination(settings, &ctx, &source, &base_dir) {
        Ok(p) => p,
        Err(e) => {
            return Ok(OrganizePreviewItem {
                file_id,
                src_path: file.path.clone(),
                dst_path: file.path.clone(),
                size: file.size,
                phash: file.phash.clone(),
                outcome: OUTCOME_ERROR.to_string(),
                detail: Some(format!("{e:#}")),
                occupant_file_id: None,
            });
        }
    };
    let dst_str = desired
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Desired path is not valid UTF-8"))?
        .to_string();
    let dst_norm = path_template::normalize_db_path(&dst_str);

    if path_template::paths_equal(&source, &desired) {
        return Ok(OrganizePreviewItem {
            file_id,
            src_path: file.path.clone(),
            dst_path: dst_norm,
            size: file.size,
            phash: file.phash.clone(),
            outcome: OUTCOME_NOOP.to_string(),
            detail: Some("already at template path".into()),
            occupant_file_id: None,
        });
    }

    crate::file_open::asking_disk();
    if path_template::destination_collides(&source, &desired) {
        let occupant = lock()?
            .find_file_occupying_path(&dst_norm, file_id)?
            .map(|f| f.id);
        return Ok(OrganizePreviewItem {
            file_id,
            src_path: file.path.clone(),
            dst_path: dst_norm,
            size: file.size,
            phash: file.phash.clone(),
            outcome: OUTCOME_COLLISION.to_string(),
            detail: Some("destination already exists".into()),
            occupant_file_id: occupant,
        });
    }

    let studios = names.library(HashMap::new);
    let folder_tags =
        folder_tags::folder_tag_names(&*lock()?, file_id, &source, settings, studios)?;
    Ok(OrganizePreviewItem {
        file_id,
        src_path: path_template::normalize_db_path(&file.path),
        dst_path: dst_norm,
        size: file.size,
        phash: file.phash.clone(),
        outcome: OUTCOME_MOVE.to_string(),
        detail: (!folder_tags.is_empty())
            .then(|| format!("將貼上標籤：{}", folder_tags.join("、"))),
        occupant_file_id: None,
    })
}

struct PendingBatchRow {
    preview: OrganizePreviewItem,
    status: &'static str,
    collision: Option<&'static str>,
    src_organized_at: Option<String>,
    /// None when the Files row is already gone (FK-safe insert)
    file_id: Option<i64>,
}

/// Confirm and execute moves for previewed `(file_id, dst_path)` pairs
pub fn execute_batch_organize(
    db: &Arc<Mutex<Database>>,
    settings: &AppSettings,
    plans: Vec<OrganizeExecutePlanItem>,
    suppressions: Option<&PathSuppression>,
) -> Result<OrganizeExecuteResult> {
    let plans = dedupe_plans(plans);
    if plans.is_empty() {
        anyhow::bail!("execute plan is empty");
    }
    let _organizing = moving::claim(db, Work::Organize);
    let template = settings.output_template.trim();
    if template.is_empty() {
        anyhow::bail!("output_template is empty");
    }

    let file_ids: Vec<i64> = plans.iter().map(|p| p.file_id).collect();
    let preview = preview_batch_organize(db, settings, Some(file_ids))?;
    let preview_by_id: HashMap<i64, OrganizePreviewItem> =
        preview.items.into_iter().map(|i| (i.file_id, i)).collect();

    let mut new_items: Vec<PendingBatchRow> = Vec::with_capacity(plans.len());
    let mut plan_changed = 0usize;
    let mut skipped = 0usize;
    // Resolve exclude roots once for the execute batch (#126 nit)
    let exclude_roots = path_template::prepare_path_roots(&settings.organize_exclude_paths);

    for plan in &plans {
        let planned_dst = path_template::normalize_db_path(&plan.dst_path);
        let (file_exists, src_path, src_organized_at) = {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            let exists = guard.file_row_exists(plan.file_id)?;
            if !exists {
                (false, None, None)
            } else {
                let file = guard.get_file_by_id(plan.file_id)?;
                let organized_at = guard.get_file_organized_at(plan.file_id)?;
                (true, Some(file.path), organized_at)
            }
        };

        // #126 S2: excluded paths stay put (same as step_move Unchanged)
        if let Some(ref path) = src_path {
            if path_template::path_is_under_any_prepared(path, &exclude_roots) {
                skipped += 1;
                new_items.push(PendingBatchRow {
                    preview: OrganizePreviewItem {
                        file_id: plan.file_id,
                        src_path: path.clone(),
                        dst_path: planned_dst,
                        size: 0,
                        phash: None,
                        outcome: OUTCOME_NOOP.to_string(),
                        detail: Some("path excluded from organize".into()),
                        occupant_file_id: None,
                    },
                    status: "skipped",
                    collision: None,
                    src_organized_at,
                    file_id: Some(plan.file_id),
                });
                continue;
            }
        }

        let Some(live) = preview_by_id.get(&plan.file_id) else {
            skipped += 1;
            new_items.push(PendingBatchRow {
                preview: OrganizePreviewItem {
                    file_id: plan.file_id,
                    src_path: unknown_src_placeholder(plan.file_id),
                    dst_path: planned_dst,
                    size: 0,
                    phash: None,
                    outcome: OUTCOME_ERROR.to_string(),
                    detail: Some("file missing from recomputed preview".into()),
                    occupant_file_id: None,
                },
                status: "skipped",
                collision: None,
                src_organized_at,
                file_id: if file_exists {
                    Some(plan.file_id)
                } else {
                    None
                },
            });
            continue;
        };

        let live_dst = path_template::normalize_db_path(&live.dst_path);
        // Template destination drifted from the confirmed plan
        if live_dst != planned_dst
            && (live.outcome == OUTCOME_MOVE || live.outcome == OUTCOME_COLLISION)
        {
            plan_changed += 1;
            let mut changed = live.clone();
            changed.detail = Some(format!(
                "preview dst changed: planned={planned_dst} live={live_dst}"
            ));
            new_items.push(PendingBatchRow {
                preview: changed,
                status: "plan_changed",
                collision: Some("plan_changed"),
                src_organized_at,
                file_id: if file_exists {
                    Some(plan.file_id)
                } else {
                    None
                },
            });
            continue;
        }

        // Same planned dst with a live collision: keep planned so the execute
        // recheck can emit skipped(destination_collides) (TOCTOU after preview).
        if live.outcome == OUTCOME_MOVE
            || (live.outcome == OUTCOME_COLLISION && live_dst == planned_dst)
        {
            let mut preview = live.clone();
            preview.dst_path = planned_dst;
            new_items.push(PendingBatchRow {
                preview,
                status: "planned",
                collision: None,
                src_organized_at,
                file_id: if file_exists {
                    Some(plan.file_id)
                } else {
                    None
                },
            });
            continue;
        }

        skipped += 1;
        let mut preview = live.clone();
        // Keep the confirmed plan dst for audit when the file vanished mid-flight
        if !file_exists || live.outcome == OUTCOME_ERROR || live.outcome == OUTCOME_MISSING {
            preview.dst_path = planned_dst;
        }
        new_items.push(PendingBatchRow {
            preview,
            status: "skipped",
            collision: None,
            src_organized_at,
            file_id: if file_exists {
                Some(plan.file_id)
            } else {
                None
            },
        });
    }

    let batch_rows: Vec<NewOrganizeBatchItem<'_>> = new_items
        .iter()
        .map(|row| NewOrganizeBatchItem {
            file_id: row.file_id,
            src_path: row.preview.src_path.as_str(),
            dst_path: row.preview.dst_path.as_str(),
            size: row.preview.size,
            phash: row.preview.phash.as_deref(),
            status: row.status,
            collision: row.collision,
            src_organized_at: row.src_organized_at.as_deref(),
        })
        .collect();

    let batch_id = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.create_organize_batch_with_items("executing", Some("batch organize"), &batch_rows)?
    };

    let mut moved = 0usize;
    let mut failed = 0usize;
    let mut unfinished = 0usize;

    let (planned_ids, studios) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let planned = guard
            .list_organize_batch_items(batch_id)?
            .into_iter()
            .filter(|i| i.status == "planned")
            .collect::<Vec<_>>();
        (planned, guard.studio_canonical_map()?)
    };

    for item in planned_ids {
        let Some(file_id) = item.file_id else {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard.update_organize_batch_item_status(
                item.id,
                "skipped",
                Some("file deleted before execute"),
            )?;
            skipped += 1;
            continue;
        };

        // Released after the path is saved, at the end of this round
        let Ok(_moving) = moving::try_claim(db, Work::File(file_id)) else {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            guard.update_organize_batch_item_status(item.id, "skipped", Some(file_busy))?;
            skipped += 1;
            continue;
        };

        let source = PathBuf::from(&item.src_path);
        let dest = PathBuf::from(&item.dst_path);
        let dst_norm = path_template::normalize_db_path(&item.dst_path);

        {
            let guard = db
                .lock()
                .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
            if path_template::destination_collides(&source, &dest) {
                guard.update_organize_batch_item_status(
                    item.id,
                    "skipped",
                    Some("destination_collides at execute"),
                )?;
                skipped += 1;
                continue;
            }
            let occupant = guard.find_file_occupying_path(&dst_norm, file_id)?;
            if let Some(occupant) = occupant.filter(|f| f.status != file_status::missing) {
                guard.update_organize_batch_item_status(
                    item.id,
                    "skipped",
                    Some(&format!(
                        "destination occupied by file_id={} at execute",
                        occupant.id
                    )),
                )?;
                skipped += 1;
                continue;
            }
            guard.update_organize_batch_item_status(item.id, "moving", None)?;
            folder_tags::tag_source_folders(&guard, file_id, &source, settings, &studios)?;
        }

        match pipeline::finalize_move(db, file_id, &source, &dest, suppressions) {
            Ok(()) => {
                let guard = db
                    .lock()
                    .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
                guard.update_organize_batch_item_status(item.id, "moved", None)?;
                moved += 1;
            }
            Err(e) => {
                let detail = format!("{e:#}");
                let guard = db
                    .lock()
                    .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
                let still_pending = guard
                    .get_pending_move_to(file_id)?
                    .map(|p| !p.trim().is_empty())
                    .unwrap_or(false);
                failed += 1;
                if still_pending {
                    unfinished += 1;
                    // Keep moving so startup reconcile / pending recovery can finish
                    let reason = format!("{result_unknown}（{detail}）");
                    guard.update_organize_batch_item_status(item.id, "moving", Some(&reason))?;
                } else {
                    guard.update_organize_batch_item_status(item.id, "failed", Some(&detail))?;
                }
                let _ = guard.insert_error_log(
                    "batch_organize",
                    Some(file_id),
                    Some(&item.src_path),
                    if still_pending { result_unknown } else { "batch organize move failed" },
                    Some(&detail),
                );
            }
        }
    }

    let items = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.set_organize_batch_status(batch_id, "completed")?;
        guard.refresh_organize_batch_statuses()?;
        guard.list_organize_batch_items(batch_id)?
    };

    Ok(OrganizeExecuteResult {
        batch_id,
        moved,
        skipped,
        failed,
        unfinished,
        plan_changed,
        items,
    })
}

#[cfg(test)]
fn undo_last_organize_batch(
    db: &Arc<Mutex<Database>>,
    suppressions: Option<&PathSuppression>,
) -> Result<OrganizeUndoResult> {
    undo_organize_batch(db, None, suppressions)
}

/// One-click undo of the latest batch that still has `moved` / `undo_refused` items.
/// `confirmed` is the batch the user was asked about; another one is not undone.
pub fn undo_organize_batch(
    db: &Arc<Mutex<Database>>,
    confirmed: Option<i64>,
    suppressions: Option<&PathSuppression>,
) -> Result<OrganizeUndoResult> {
    // Waiting would undo the batch that is running now, not the one the user confirmed
    let _organizing = moving::try_claim(db, Work::Organize).map_err(|busy| match busy {
        Work::Restore => anyhow::anyhow!("正在還原備份，請等它完成後再試一次"),
        _ => anyhow::anyhow!("正在整理或還原檔案，請等它完成後再按一次「還原上一批」"),
    })?;
    let batch = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard
            .latest_undoable_organize_batch()?
            .ok_or_else(|| anyhow::anyhow!("no undoable organize batch"))?
    };
    if confirmed.is_some_and(|id| id != batch.id) {
        anyhow::bail!(
            "可以還原的批次已經變成 #{}，尚未還原。請重新確認後再按一次「還原上一批」",
            batch.id
        );
    }

    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.set_organize_batch_status(batch.id, "undoing")?;
    }

    let undo_items = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let mut items = guard.list_organize_batch_items(batch.id)?;
        items.retain(|i| i.status == "moved" || i.status == "undo_refused");
        items.reverse();
        items
    };

    let mut undone = 0usize;
    let mut refused = 0usize;
    let mut unfinished = 0usize;

    for item in undo_items {
        match undo_one_item(db, &item, suppressions) {
            Ok(true) => undone += 1,
            Ok(false) => refused += 1,
            Err(e) => {
                let detail = format!("{e:#}");
                if let Ok(guard) = db.lock() {
                    let still_pending = item
                        .file_id
                        .map(|fid| {
                            guard
                                .get_pending_move_to(fid)
                                .ok()
                                .flatten()
                                .map(|p| !p.trim().is_empty())
                                .unwrap_or(false)
                        })
                        .unwrap_or(false);
                    if still_pending {
                        // Mirror execute: leave undoing so startup reconcile can finish
                        unfinished += 1;
                        let _ = guard.update_organize_batch_item_status(
                            item.id,
                            "undoing",
                            Some(&format!("{result_unknown}（{detail}）")),
                        );
                    } else {
                        let _ = guard.record_organize_undo_refusal(
                            item.id,
                            false,
                            &detail,
                            MAX_ORGANIZE_UNDO_ATTEMPTS,
                        );
                        refused += 1;
                    }
                    let _ = guard.insert_error_log(
                        "batch_undo",
                        item.file_id,
                        Some(&item.dst_path),
                        "batch undo failed",
                        Some(&detail),
                    );
                } else {
                    refused += 1;
                }
            }
        }
    }

    let (batch, items) = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        guard.refresh_organize_batch_statuses()?;
        let batch = guard.get_organize_batch(batch.id)?;
        let items = guard.list_organize_batch_items(batch.id)?;
        (batch, items)
    };

    let can_retry = items
        .iter()
        .any(|i| i.status == "undo_refused" || i.status == "moved");
    let hint = if unfinished > 0 {
        Some(format!("另有 {unfinished} 個檔案{result_unknown}"))
    } else if can_retry {
        Some("部分檔案還原被拒絕（可再次點「還原上一批」重試符合條件者）".into())
    } else if refused > 0 {
        Some("部分檔案還原永久失敗（目的地消失或已達重試上限）".into())
    } else {
        None
    };

    Ok(OrganizeUndoResult {
        batch_id: batch.id,
        undone,
        refused,
        can_retry,
        hint,
        batch,
        items,
    })
}

fn undo_one_item(
    db: &Arc<Mutex<Database>>,
    item: &OrganizeBatchItem,
    suppressions: Option<&PathSuppression>,
) -> Result<bool> {
    let Some(file_id) = item.file_id else {
        refuse_undo(
            db,
            item,
            true,
            "undo refused: file row deleted",
            "file_id is NULL",
        )?;
        return Ok(false);
    };

    let Ok(_moving) = moving::try_claim(db, Work::File(file_id)) else {
        undo_later(db, item, file_busy)?;
        return Ok(false);
    };

    // refuse_undo locks the database itself: never call it with the guard held
    let found = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?
        .get_file_by_id(file_id);
    let Ok(current) = found else {
        refuse_undo(
            db,
            item,
            true,
            "undo refused: file row deleted",
            &format!("file_id={file_id}"),
        )?;
        return Ok(false);
    };
    let current_path = path_template::normalize_db_path(&current.path);
    let expected_dst = path_template::normalize_db_path(&item.dst_path);
    let expected_src = path_template::normalize_db_path(&item.src_path);

    if current_path != expected_dst {
        refuse_undo(
            db,
            item,
            true,
            "undo refused: Files.path is not the logged destination",
            &format!("path={current_path} expected={expected_dst}"),
        )?;
        return Ok(false);
    }

    let dest = Path::new(&item.dst_path);
    if !pipeline::source_parent_reachable(dest) {
        undo_later(db, item, drive_missing)?;
        return Ok(false);
    }
    if !dest.is_file() {
        refuse_undo(
            db,
            item,
            true,
            "undo refused: destination file missing on disk",
            &item.dst_path,
        )?;
        return Ok(false);
    }

    if !dest_matches_mover_identity(dest, item.size, item.phash.as_deref())? {
        let dest_size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        if dest_size == item.size && crate::phash::calculate_video_phash(dest).is_err() {
            undo_later(db, item, "無法計算影片指紋來核對，請確認 FFmpeg 可用後再試一次")?;
            return Ok(false);
        }
        refuse_undo(
            db,
            item,
            false,
            "undo refused: size/phash mismatch at destination",
            &format!(
                "logged_size={} dest_size={} phash={:?}",
                item.size, dest_size, item.phash
            ),
        )?;
        return Ok(false);
    }

    let src = Path::new(&item.src_path);
    if src.exists() && !path_template::paths_equal(src, dest) {
        refuse_undo(
            db,
            item,
            false,
            "undo refused: source path occupied on disk",
            &item.src_path,
        )?;
        return Ok(false);
    }

    let occupant = {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let occupant = guard
            .find_file_occupying_path(&expected_src, file_id)?
            .filter(|f| f.status != file_status::missing);
        if occupant.is_none() {
            guard.update_organize_batch_item_status(item.id, "undoing", None)?;
        }
        occupant
    };
    if let Some(occupant) = occupant {
        refuse_undo(
            db,
            item,
            false,
            "undo refused: source path occupied by another Files row",
            &format!("occupant_id={} path={}", occupant.id, occupant.path),
        )?;
        return Ok(false);
    }

    let organized = OrganizedAtWrite::Restore(item.src_organized_at.clone());
    let moved =
        pipeline::finalize_move_with_organized(db, file_id, dest, src, suppressions, organized);
    // Moving creates the original folder, unless its drive is not there
    if moved.is_err() && dest.is_file() && !pipeline::source_parent_reachable(src) {
        undo_later(db, item, drive_missing)?;
        return Ok(false);
    }
    moved.with_context(|| format!("undo move {} → {}", item.dst_path, item.src_path))?;

    {
        let guard = db
            .lock()
            .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
        let after = guard.get_file_by_id(file_id)?;
        if path_template::normalize_db_path(&after.path) != expected_src {
            anyhow::bail!(
                "undo completed but Files.path is {} not {}",
                after.path,
                expected_src
            );
        }
        guard.update_organize_batch_item_status(item.id, "undone", None)?;
    }
    Ok(true)
}

/// The item stays `moving` / `undoing` and its `pending_move_to` stays set
#[allow(non_upper_case_globals)]
const result_unknown: &str = "結果不明：無法確認原檔是否還在，新檔先保留，下次啟動時會自動收尾";

#[allow(non_upper_case_globals)]
const file_busy: &str = "背景工作或路徑碰撞處理正在搬移這個檔案，請稍後再試一次";

#[allow(non_upper_case_globals)]
const drive_missing: &str = "找不到檔案所在的資料夾，請確認硬碟已接上後再試一次";

/// The reason says nothing about the file itself, so this try does not count
fn undo_later(db: &Arc<Mutex<Database>>, item: &OrganizeBatchItem, reason: &str) -> Result<()> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    guard.update_organize_batch_item_status(item.id, "undo_refused", Some(reason))?;
    let _ = guard.insert_error_log(
        "batch_undo",
        item.file_id,
        Some(&item.dst_path),
        reason,
        None,
    );
    Ok(())
}

fn refuse_undo(
    db: &Arc<Mutex<Database>>,
    item: &OrganizeBatchItem,
    permanent: bool,
    message: &str,
    detail: &str,
) -> Result<()> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    guard.record_organize_undo_refusal(item.id, permanent, detail, MAX_ORGANIZE_UNDO_ATTEMPTS)?;
    let _ = guard.insert_error_log(
        "batch_undo",
        item.file_id,
        Some(&item.dst_path),
        message,
        Some(detail),
    );
    Ok(())
}

/// After startup `recover_pending_moves`, heal batch item statuses left as moving/undoing
pub fn reconcile_organize_batches_after_recovery(db: &Arc<Mutex<Database>>) -> Result<usize> {
    let guard = db
        .lock()
        .map_err(|e| anyhow::anyhow!("Database lock error: {}", e))?;
    Ok(guard.reconcile_organize_batch_items_after_recovery()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Metadata;
    use crate::pipeline::{self, finalize_move_fault, recover_pending_moves, PipelineOptions};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = crate::test_dir().join(format!("idam-batch-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn open_db(dir: &Path) -> Arc<Mutex<Database>> {
        let path = dir.join("test.db");
        Arc::new(Mutex::new(
            Database::new(path.to_str().expect("utf8")).expect("db"),
        ))
    }

    fn settings_with_template(template: &str) -> AppSettings {
        AppSettings {
            output_template: template.to_string(),
            ..AppSettings::default()
        }
    }

    fn seed_file(db: &Arc<Mutex<Database>>, path: &Path, title: &str) -> i64 {
        seed_file_with_studio(db, path, title, "Studio")
    }

    fn seed_file_with_studio(
        db: &Arc<Mutex<Database>>,
        path: &Path,
        title: &str,
        studio: &str,
    ) -> i64 {
        let bytes = b"batch-organize-fixture-bytes";
        fs::write(path, bytes).expect("write");
        let guard = db.lock().expect("lock");
        let id = guard
            .insert_file(path.to_str().expect("utf8"), bytes.len() as u64, None)
            .expect("insert");
        let meta = Metadata {
            file_id: id,
            title: Some(title.into()),
            studio: Some(studio.into()),
            release_date: Some("2024-01-01".into()),
            summary: None,
            cover_image: None,
            sprite_sheet_path: None,
            source_type: Some("test".into()),
        };
        guard.update_metadata(&meta).expect("meta");
        id
    }

    fn plans_from_preview(preview: &OrganizePreviewResult) -> Vec<OrganizeExecutePlanItem> {
        preview
            .items
            .iter()
            .filter(|i| i.outcome == OUTCOME_MOVE)
            .map(|i| OrganizeExecutePlanItem {
                file_id: i.file_id,
                dst_path: i.dst_path.clone(),
            })
            .collect()
    }

    fn file_has_organized_at_col(db: &Database, file_id: i64) -> bool {
        db.organized_at_is_set(file_id).expect("organized_at probe")
    }

    /// Preview + execute again and again: only the first round may move the file
    fn assert_second_round_is_noop(template: &str, rooted: bool, title: Option<&str>) {
        let root = temp_root("repeat");
        let db = open_db(&root);
        let src = root.join("inbox").join("ABC-123.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "x");
        {
            let guard = db.lock().unwrap();
            let mut meta = guard.get_metadata(id).unwrap().unwrap();
            meta.title = title.map(str::to_string);
            guard.update_metadata(&meta).unwrap();
        }
        let mut settings = settings_with_template(template);
        if rooted {
            settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
        }
        let first = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(first.items[0].outcome, OUTCOME_MOVE, "{template} {rooted}");
        execute_batch_organize(&db, &settings, plans_from_preview(&first), None).expect("exec");
        let second = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(
            second.items[0].outcome, OUTCOME_NOOP,
            "{template} rooted={rooted} title={title:?}: {} -> {}",
            second.items[0].src_path, second.items[0].dst_path
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// One video whose move copies like between drives; `during` runs in the middle of it
    fn organize_with(
        label: &str,
        during: impl FnOnce(Arc<Mutex<Database>>, i64, AppSettings) + 'static,
    ) -> (PathBuf, Arc<Mutex<Database>>, i64, OrganizeExecuteResult) {
        let root = temp_root(label);
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        let id = seed_file(&db, &src, "T");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
        let plans = plans_from_preview(&preview_batch_organize(&db, &settings, None).unwrap());
        let (db2, settings2) = (Arc::clone(&db), settings.clone());
        path_template::copy_fault::arm_copy(move || during(db2, id, settings2));
        let done = execute_batch_organize(&db, &settings, plans, None).unwrap();
        (root, db, id, done)
    }

    #[test]
    fn the_queue_waits_for_a_file_the_batch_is_copying() {
        let (send, worker) = std::sync::mpsc::channel();
        let (root, db, id, done) = organize_with("queue_race", move |db, id, settings| {
            let thread = std::thread::spawn(move || {
                pipeline::step_move_for_test(&db, id, &settings).map_err(|e| format!("{e:#}"))
            });
            // Long enough for the worker to reach the file
            std::thread::sleep(std::time::Duration::from_millis(300));
            send.send(thread).unwrap();
        });
        assert_eq!((done.moved, done.failed), (1, 0), "{:?}", done.items);
        let worker = worker.recv().unwrap().join().unwrap();
        assert_eq!(worker, Ok(false), "nothing left to move");
        let dest = root.join("lib").join("Studio").join("T.mp4");
        assert!(dest.is_file());
        let path = db.lock().unwrap().get_file_by_id(id).unwrap().path;
        assert!(path_template::paths_equal(Path::new(&path), &dest));
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        let _ = fs::remove_dir_all(&root);
    }

    /// The source is deleted, but its folder can no longer be read
    #[cfg(unix)]
    fn organize_with_unknown_result(
        label: &str,
    ) -> (PathBuf, Arc<Mutex<Database>>, i64, OrganizeExecuteResult) {
        use std::os::unix::fs::PermissionsExt;
        let (root, db, id, done) = organize_with(label, |db, id, _| {
            let src = PathBuf::from(db.lock().unwrap().get_file_by_id(id).unwrap().path);
            fs::remove_file(&src).unwrap();
            let offline = fs::Permissions::from_mode(0o000);
            fs::set_permissions(src.parent().unwrap(), offline).unwrap();
        });
        fs::set_permissions(root.join("inbox"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!((done.moved, done.failed, done.unfinished), (0, 1, 1));
        assert!(done.items[0].error.as_deref().unwrap().contains("結果不明"));
        // This test has one drive only; between two, file ids do not compare
        let guard = db.lock().unwrap();
        guard.set_pending_move_to(id, &done.items[0].dst_path, None).unwrap();
        drop(guard);
        (root, db, id, done)
    }

    #[cfg(unix)]
    #[test]
    fn a_move_with_unknown_result_can_be_undone_once_the_queue_finished_it() {
        let (root, db, id, _) = organize_with_unknown_result("unknown_queue");
        undo_last_organize_batch(&db, None).expect_err("nothing moved yet");
        assert!(pipeline::recover_pending_move_for(&db, id).unwrap());
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        assert!(root.join("inbox").join("a.mp4").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    /// A scan before the next start imports the new file as another video
    #[cfg(unix)]
    #[test]
    fn a_move_with_unknown_result_is_finished_after_a_scan_imported_the_file() {
        for data in ["", "rating", "title", "play"] {
            let (root, db, id, done) = organize_with_unknown_result("unknown_scan");
            let dst = &done.items[0].dst_path;
            let import = {
                let guard = db.lock().unwrap();
                guard.update_file_status(id, file_status::missing).unwrap();
                let import = guard.insert_file(dst, done.items[0].size, None).unwrap();
                guard.set_cover_image_if_empty(import, "/covers/2.jpg").unwrap();
                match data {
                    "rating" => guard.set_file_rating(import, Some(5)).unwrap(),
                    "title" => {
                        let mut meta = guard.get_metadata(import).unwrap().unwrap();
                        meta.title = Some("Scraped".into());
                        guard.update_metadata(&meta).unwrap();
                    }
                    "play" => guard.record_file_play(import).unwrap(),
                    _ => {}
                }
                import
            };
            let entry = |id| {
                let guard = db.lock().unwrap();
                let snapshot = guard.get_file_personal_snapshot(id).unwrap();
                format!("{snapshot:?} {:?}", guard.get_metadata(id).unwrap())
            };
            let before = entry(import);
            // The move ends in any case
            assert_eq!(recover_pending_moves(&db).unwrap(), 1, "{data}");
            assert_eq!(recover_pending_moves(&db).unwrap(), 0, "{data}");
            let after = entry(import);
            let guard = db.lock().unwrap();
            guard.reconcile_organize_batch_items_of(None).unwrap();
            let item = &guard.list_organize_batch_items(done.batch_id).unwrap()[0];
            let file = guard.get_file_by_id(id).unwrap();
            if data.is_empty() {
                assert!(guard.get_file_by_id(import).is_err());
                assert_eq!((&file.path, file.status.as_str()), (dst, file_status::ready));
                assert_eq!(item.status, "moved");
            } else {
                // Data the user gave the new entry is not thrown away
                assert_eq!(after, before);
                assert_eq!(file.path, done.items[0].src_path);
                assert_eq!(file.status, file_status::missing);
                assert_eq!(item.status, "failed");
                let logs = guard.list_error_logs(5).unwrap();
                let both = [format!("#{import}"), format!("#{id}")];
                assert!(logs.iter().any(|l| both.iter().all(|id| l.message.contains(id))), "{logs:?}");
            }
            drop(guard);
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn undo_refuses_another_batch_than_the_confirmed_one() {
        let (root, db, _, done) = organize_with("undo_other", |_, _, _| {});
        let err = undo_organize_batch(&db, Some(done.batch_id + 1), None).unwrap_err();
        assert!(err.to_string().contains(&format!("#{}", done.batch_id)), "{err}");
        assert!(Path::new(&done.items[0].dst_path).is_file());
        assert_eq!(undo_organize_batch(&db, Some(done.batch_id), None).unwrap().undone, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_does_not_wait_for_a_running_batch() {
        let (send, undone) = std::sync::mpsc::channel();
        let (root, db, _, done) = organize_with("undo_race", move |db, _, _| {
            let undo = undo_last_organize_batch(&db, None);
            send.send(undo.map(|_| ()).map_err(|e| format!("{e:#}"))).unwrap();
        });
        let refused = undone.recv().unwrap().unwrap_err();
        assert!(refused.contains("正在整理"), "{refused}");
        assert_eq!(done.moved, 1);
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_batch_and_undo_skip_a_file_the_queue_is_moving() {
        let root = temp_root("busy");
        let db = open_db(&root);
        let src = root.join("a.mp4");
        let id = seed_file(&db, &src, "T");
        let settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        let plans = plans_from_preview(&preview_batch_organize(&db, &settings, None).unwrap());
        let queue_moves = moving::claim(&db, Work::File(id));
        let done = execute_batch_organize(&db, &settings, plans.clone(), None).unwrap();
        assert_eq!((done.moved, done.skipped, done.failed), (0, 1, 0));
        assert_eq!(done.items[0].error.as_deref(), Some(file_busy));
        assert!(src.is_file());
        drop(queue_moves);

        assert_eq!(execute_batch_organize(&db, &settings, plans, None).unwrap().moved, 1);
        let queue_moves = moving::claim(&db, Work::File(id));
        let undo = undo_last_organize_batch(&db, None).unwrap();
        assert_eq!((undo.undone, undo.can_retry), (0, true));
        drop(queue_moves);
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        assert!(src.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_backup_cannot_be_restored_while_files_are_organized() {
        let (send, restored) = std::sync::mpsc::channel();
        let (root, db, _, done) = organize_with("restore_race", move |db, _, _| {
            let dir = Path::new(db.lock().unwrap().path()).with_file_name("backups");
            let backup = crate::db_backup::create_backup(&db, &dir, 5, false).unwrap();
            let restore = || {
                crate::db_backup::restore_from_backup(&db, Path::new(&backup.path), &dir, 5)
            };
            send.send(restore().map_err(|e| format!("{e:#}"))).unwrap();
        });
        let refused = restored.recv().unwrap().unwrap_err();
        assert!(refused.contains("還原上一批"), "{refused}");
        assert_eq!(done.moved, 1);
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        let backups = root.join("backups");
        let list = crate::db_backup::list_backups(&backups).unwrap();
        crate::db_backup::restore_from_backup(&db, Path::new(&list[0].path), &backups, 5)
            .expect("allowed again afterwards");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn organizing_again_keeps_file_in_place() {
        for rooted in [true, false] {
            for title in [Some("Title"), None] {
                assert_second_round_is_noop("{{studio}}/{{date}}_{{title}}.{{ext}}", rooted, title);
                assert_second_round_is_noop("{{studio}}/{{date}}_{{filename}}", rooted, title);
            }
        }
    }

    #[test]
    fn a_new_title_renames_the_file_without_nesting_folders() {
        for rooted in [true, false] {
            let root = temp_root("retitle");
            let db = open_db(&root);
            let src = root.join("inbox").join("a.mp4");
            fs::create_dir_all(src.parent().unwrap()).unwrap();
            let id = seed_file(&db, &src, "Old");
            let mut settings = AppSettings::default();
            if rooted {
                settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
            }
            let folder = root.join(if rooted { "lib" } else { "inbox" }).join("Studio");
            for title in ["Old", "New", "Newer"] {
                {
                    let guard = db.lock().unwrap();
                    let mut meta = guard.get_metadata(id).unwrap().unwrap();
                    meta.title = Some(title.into());
                    guard.update_metadata(&meta).unwrap();
                }
                let preview = preview_batch_organize(&db, &settings, Some(vec![id])).unwrap();
                execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).unwrap();
                let path = db.lock().unwrap().get_file_by_id(id).unwrap().path;
                let want = folder.join(format!("2024-01-01_{title}.mp4"));
                assert!(path_template::paths_equal(Path::new(&path), &want), "{rooted}: {path}");
            }
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// Another file has the plain name, so the user chose `_2` for this one
    #[test]
    fn a_numbered_name_the_user_chose_is_in_place() {
        for rooted in [true, false] {
            let root = temp_root("numbered");
            let db = open_db(&root);
            let folder = root.join("lib").join("Studio");
            fs::create_dir_all(&folder).unwrap();
            let plain = folder.join("2024-01-01_T.mp4");
            seed_file(&db, &plain, "T");
            let id = seed_file(&db, &folder.join("2024-01-01_T_2.mp4"), "T");
            let mut settings = AppSettings::default();
            if rooted {
                settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
            }
            let outcome = || {
                let preview = preview_batch_organize(&db, &settings, Some(vec![id])).unwrap();
                preview.items[0].outcome.clone()
            };
            assert_eq!(outcome(), OUTCOME_COLLISION, "a number alone says nothing");
            {
                let guard = db.lock().unwrap();
                guard.mark_path_collision_atomic(id, plain.to_str().unwrap(), None).unwrap();
                guard.resolve_path_collision(id, "suffix").unwrap();
            }
            assert_eq!(outcome(), OUTCOME_NOOP, "{rooted}");
            {
                let guard = db.lock().unwrap();
                let (old, new) = (guard.get_file_by_id(id).unwrap().path, folder.join("x.mp4"));
                fs::rename(&old, &new).unwrap();
                guard.heal_moved_path(id, &old, new.to_str().unwrap()).unwrap();
            }
            assert_eq!(outcome(), OUTCOME_COLLISION, "another name is not the chosen one");
            {
                let guard = db.lock().unwrap();
                let mut meta = guard.get_metadata(id).unwrap().unwrap();
                meta.title = Some("New".into());
                guard.update_metadata(&meta).unwrap();
            }
            assert_eq!(outcome(), OUTCOME_MOVE, "a new title still renames it");
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn file_without_metadata_stays_in_place() {
        let root = temp_root("nometa");
        let db = open_db(&root);
        let src = root.join("ABC-123.mp4");
        fs::write(&src, b"x").unwrap();
        let id = db.lock().unwrap().insert_file(src.to_str().unwrap(), 1, None).unwrap();
        let mut settings = AppSettings::default();
        settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.items[0].outcome, OUTCOME_BLOCKED);
        assert_eq!(preview.move_count, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn moved_file_is_tagged_with_its_original_folder() {
        let root = temp_root("folder-tags");
        let db = open_db(&root);
        let src = root.join("videos").join("戶外").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        let id = seed_file(&db, &src, "T");
        let mut settings = AppSettings::default();
        settings.scan_directories = vec![root.join("videos").to_string_lossy().to_string()];
        settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.items[0].detail.as_deref(), Some("將貼上標籤：戶外"));
        let names = || -> Vec<String> {
            let tags = db.lock().unwrap().get_file_tags(id).unwrap();
            tags.into_iter().map(|t| t.name).collect()
        };
        assert!(names().is_empty(), "preview must not write");
        let exec =
            execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).expect("exec");
        assert_eq!(exec.moved, 1);
        assert_eq!(names(), vec!["戶外".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parts_of_one_release_do_not_collide() {
        let root = temp_root("parts");
        let db = open_db(&root);
        let ids = ["ABC-123-CD1.mp4", "ABC-123-CD2.mp4"].map(|n| seed_file(&db, &root.join(n), "T"));
        let preview =
            preview_batch_organize(&db, &AppSettings::default(), Some(ids.to_vec())).expect("preview");
        assert_eq!(preview.move_count, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dedupe_plans_keeps_first_per_file_id() {
        let plans = vec![
            OrganizeExecutePlanItem {
                file_id: 1,
                dst_path: "/a".into(),
            },
            OrganizeExecutePlanItem {
                file_id: 2,
                dst_path: "/b".into(),
            },
            OrganizeExecutePlanItem {
                file_id: 1,
                dst_path: "/a-dup".into(),
            },
        ];
        let out = dedupe_plans(plans);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].file_id, 1);
        assert_eq!(out[0].dst_path, "/a");
        assert_eq!(out[1].file_id, 2);
    }

    #[test]
    fn preview_and_execute_fold_studio_case_into_one_folder() {
        // #128: Studio / studio / STUDIO share one folder in preview and execute
        let root = temp_root("studio-case-fold");
        let db = open_db(&root);
        let out_root = root.join("library");
        fs::create_dir_all(&out_root).expect("mkdir out");
        let src_a = root.join("inbox").join("a.mp4");
        let src_b = root.join("inbox").join("b.mp4");
        let src_c = root.join("inbox").join("c.mp4");
        let src_d = root.join("inbox").join("d.mp4");
        fs::create_dir_all(src_a.parent().unwrap()).expect("mkdir inbox");
        // Majority spelling Studio (2) beats studio / STUDIO
        let id_a = seed_file_with_studio(&db, &src_a, "One", "Studio");
        let id_b = seed_file_with_studio(&db, &src_b, "Two", "studio");
        let id_c = seed_file_with_studio(&db, &src_c, "Three", "STUDIO");
        let id_d = seed_file_with_studio(&db, &src_d, "Four", "Studio");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_output_root = out_root.to_string_lossy().to_string();

        let preview = preview_batch_organize(
            &db,
            &settings,
            Some(vec![id_a, id_b, id_c, id_d]),
        )
        .expect("preview");
        assert_eq!(preview.move_count, 4);
        let parents: Vec<PathBuf> = preview
            .items
            .iter()
            .map(|i| {
                PathBuf::from(&i.dst_path)
                    .parent()
                    .expect("parent")
                    .to_path_buf()
            })
            .collect();
        assert!(parents.windows(2).all(|w| w[0] == w[1]));
        let folder_name = parents[0]
            .file_name()
            .and_then(|s| s.to_str())
            .expect("folder name");
        assert_eq!(folder_name, "Studio");

        let exec =
            execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).expect("exec");
        assert_eq!(exec.moved, 4);
        assert_eq!(exec.plan_changed, 0);
        for item in &preview.items {
            assert!(
                PathBuf::from(&item.dst_path).is_file(),
                "execute must land at preview dst {}",
                item.dst_path
            );
        }
        let studio_dirs: Vec<_> = fs::read_dir(&out_root)
            .expect("read out")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .collect();
        assert_eq!(studio_dirs.len(), 1);
        assert_eq!(
            studio_dirs[0].file_name().to_string_lossy(),
            folder_name
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_prefers_existing_studio_dir_casing() {
        let root = temp_root("studio-existing-dir");
        let db = open_db(&root);
        let out_root = root.join("library");
        let existing = out_root.join("Studio");
        fs::create_dir_all(&existing).expect("mkdir Studio");
        let src = root.join("inbox").join("clip.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir inbox");
        let id = seed_file_with_studio(&db, &src, "Clip", "studio");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_output_root = out_root.to_string_lossy().to_string();

        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.move_count, 1);
        let expected = path_template::normalize_db_path(
            existing.join("Clip.mp4").to_str().expect("utf8"),
        );
        assert_eq!(preview.items[0].dst_path, expected);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_relative_template_uses_organize_output_root() {
        let root = temp_root("preview-root");
        let db = open_db(&root);
        let out_root = root.join("library");
        fs::create_dir_all(&out_root).expect("mkdir out");
        let src_a = root.join("inbox").join("a").join("one.mp4");
        let src_b = root.join("inbox").join("b").join("two.mp4");
        fs::create_dir_all(src_a.parent().unwrap()).expect("mkdir a");
        fs::create_dir_all(src_b.parent().unwrap()).expect("mkdir b");
        let id_a = seed_file(&db, &src_a, "One");
        let id_b = seed_file(&db, &src_b, "Two");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_output_root = out_root.to_string_lossy().to_string();

        let preview =
            preview_batch_organize(&db, &settings, Some(vec![id_a, id_b])).expect("preview");
        assert_eq!(preview.move_count, 2);
        let expected_prefix =
            path_template::normalize_db_path(out_root.join("Studio").to_str().expect("utf8"));
        for item in &preview.items {
            assert_eq!(item.outcome, OUTCOME_MOVE);
            assert!(
                item.dst_path.starts_with(&expected_prefix),
                "dst {} must sit under organize root studio folder {}",
                item.dst_path,
                expected_prefix
            );
            assert!(
                !item.dst_path.contains("inbox"),
                "dst must not follow source parent: {}",
                item.dst_path
            );
        }
        // Same studio → one shared folder under the root
        let dir_a = PathBuf::from(&preview.items[0].dst_path)
            .parent()
            .map(|p| p.to_path_buf());
        let dir_b = PathBuf::from(&preview.items[1].dst_path)
            .parent()
            .map(|p| p.to_path_buf());
        assert_eq!(dir_a, dir_b);
        assert!(src_a.is_file() && src_b.is_file(), "preview must not move");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_absolute_template_ignores_organize_output_root() {
        let root = temp_root("preview-abs");
        let db = open_db(&root);
        let src = root.join("inbox").join("clip.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Clip");
        let abs_dest_root = root.join("absolute-out");
        fs::create_dir_all(&abs_dest_root).expect("mkdir abs");
        let template = format!(
            "{}/{{{{studio}}}}/{{{{title}}}}.{{{{ext}}}}",
            abs_dest_root.to_string_lossy().replace('\\', "/")
        );
        let mut settings = settings_with_template(&template);
        settings.organize_output_root = root.join("ignored-root").to_string_lossy().to_string();

        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.move_count, 1);
        let dst = &preview.items[0].dst_path;
        let expected = path_template::normalize_db_path(
            abs_dest_root
                .join("Studio")
                .join("Clip.mp4")
                .to_str()
                .expect("utf8"),
        );
        assert_eq!(dst, &expected);
        assert!(
            !dst.contains("ignored-root"),
            "absolute template must ignore organize root: {dst}"
        );
        assert!(src.is_file(), "preview must not move");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_skips_organize_exclude_paths() {
        let root = temp_root("preview-exclude");
        let db = open_db(&root);
        let keep = root.join("keep").join("clip.mp4");
        let skip = root.join("games").join("skip.mp4");
        fs::create_dir_all(keep.parent().unwrap()).expect("mkdir keep");
        fs::create_dir_all(skip.parent().unwrap()).expect("mkdir games");
        let keep_id = seed_file(&db, &keep, "Keep");
        let skip_id = seed_file(&db, &skip, "Skip");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_exclude_paths = vec![root.join("games").to_string_lossy().to_string()];

        let preview =
            preview_batch_organize(&db, &settings, Some(vec![keep_id, skip_id])).expect("preview");
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].file_id, keep_id);
        assert!(keep.is_file() && skip.is_file(), "preview must not move");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_and_options_agree_leftover_needs_move_when_root_set() {
        // #126 B1: preview MOVE and one-click options enable_move must agree
        let root = temp_root("b1-agree");
        let db = open_db(&root);
        let out_root = root.join("library");
        let leftover = root.join("inbox").join("Studio").join("One.mp4");
        fs::create_dir_all(leftover.parent().unwrap()).expect("mkdir");
        fs::create_dir_all(&out_root).expect("mkdir out");
        let id = seed_file(&db, &leftover, "One");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_output_root = out_root.to_string_lossy().to_string();

        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].outcome, OUTCOME_MOVE);
        assert!(
            preview.items[0].dst_path.contains("library"),
            "dst should sit under organize root: {}",
            preview.items[0].dst_path
        );

        assert!(
            !pipeline::destination_equals_source(
                &db,
                id,
                &settings,
                &mut StudioNames::default()
            )
            .expect("eq"),
            "destination_equals_source must be false for leftover"
        );
        let opts = pipeline::options_for_existing_file(
            &db.lock().unwrap(),
            id,
            &PipelineOptions::default(),
            Some(&settings),
        )
        .expect("opts");
        assert!(opts.enable_move, "one-click must still plan a move");
        assert!(leftover.is_file(), "preview must not move");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_skips_organize_exclude_paths() {
        // #126 S2
        let root = temp_root("exec-exclude");
        let db = open_db(&root);
        let skip = root.join("games").join("skip.mp4");
        fs::create_dir_all(skip.parent().unwrap()).expect("mkdir");
        let skip_id = seed_file(&db, &skip, "Skip");
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        settings.organize_exclude_paths = vec![root.join("games").to_string_lossy().to_string()];

        let plans = vec![OrganizeExecutePlanItem {
            file_id: skip_id,
            dst_path: root
                .join("Studio")
                .join("Skip.mp4")
                .to_string_lossy()
                .to_string(),
        }];
        let exec = execute_batch_organize(&db, &settings, plans, None).expect("exec");
        assert_eq!(exec.moved, 0);
        assert!(exec.skipped >= 1);
        assert!(skip.is_file(), "excluded file must not move");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_is_read_only_no_fs_or_db_path_change() {
        let root = temp_root("preview-ro");
        let db = open_db(&root);
        let src = root.join("inbox").join("clip.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Clip");
        let before = fs::read(&src).expect("read");
        let settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");

        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.move_count, 1);
        assert_eq!(preview.items[0].outcome, OUTCOME_MOVE);
        assert!(preview.items[0].dst_path.contains("Studio"));
        assert!(src.is_file(), "preview must not move the file");
        assert_eq!(fs::read(&src).expect("read"), before);
        let guard = db.lock().expect("lock");
        let file = guard.get_file_by_id(id).expect("file");
        assert_eq!(
            path_template::normalize_db_path(&file.path),
            path_template::normalize_db_path(src.to_str().unwrap()),
            "preview must not change Files.path"
        );
        assert!(
            guard.latest_undoable_organize_batch().unwrap().is_none(),
            "preview must not create a batch"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_dedupes_same_destination_within_batch() {
        let root = temp_root("preview-dedupe");
        let db = open_db(&root);
        let src_a = root.join("inbox").join("a.mp4");
        let src_b = root.join("inbox").join("b.mp4");
        fs::create_dir_all(src_a.parent().unwrap()).expect("mkdir");
        let id_a = seed_file(&db, &src_a, "SameTitle");
        let id_b = seed_file(&db, &src_b, "SameTitle");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");

        let preview =
            preview_batch_organize(&db, &settings, Some(vec![id_a, id_b])).expect("preview");
        assert_eq!(preview.move_count, 1);
        let outcomes: HashMap<i64, String> = preview
            .items
            .iter()
            .map(|i| (i.file_id, i.outcome.clone()))
            .collect();
        assert_eq!(outcomes.get(&id_a).map(String::as_str), Some(OUTCOME_MOVE));
        assert_eq!(
            outcomes.get(&id_b).map(String::as_str),
            Some(OUTCOME_COLLISION)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_skips_when_preview_destination_changed() {
        let root = temp_root("plan-changed");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let mut plans = plans_from_preview(&preview);
        assert_eq!(plans.len(), 1);
        plans[0].dst_path = root.join("lib").join("Stale.mp4").to_string_lossy().into();

        let exec = execute_batch_organize(&db, &settings, plans, None).expect("exec");
        assert_eq!(exec.moved, 0);
        assert_eq!(exec.plan_changed, 1);
        assert!(src.is_file(), "plan_changed must not move");
        assert!(
            exec.items.iter().any(|i| i.status == "plan_changed"),
            "expected plan_changed item got {:?}",
            exec.items
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_rechecks_collision_before_finalize() {
        let root = temp_root("exec-recheck");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        assert_eq!(preview.move_count, 1);
        let plans = plans_from_preview(&preview);
        let dest = PathBuf::from(&plans[0].dst_path);
        // Place an occupant after preview so recheck must skip
        fs::create_dir_all(dest.parent().unwrap()).expect("mkdir dest");
        fs::write(&dest, b"occupant-after-preview").expect("write occupant");

        let exec = execute_batch_organize(&db, &settings, plans, None).expect("exec");
        assert_eq!(exec.moved, 0);
        assert!(
            exec.items.iter().any(|i| {
                i.status == "skipped"
                    && i.error
                        .as_deref()
                        .is_some_and(|e| e.contains("destination_collides"))
            }),
            "expected skipped(destination_collides) got {:?}",
            exec.items
        );
        assert!(src.is_file(), "source must remain");
        assert!(dest.is_file(), "occupant must remain");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subtitles_move_with_the_video_and_back_on_undo() {
        let root = temp_root("exec-undo-subs");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let subtitle = src.with_file_name("a.zh.srt");
        fs::write(&subtitle, "text").expect("subtitle");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let dest = PathBuf::from(&exec.items[0].dst_path);
        let moved = dest.with_file_name("Alpha.zh.srt");
        assert_eq!(fs::read_to_string(&moved).expect("moved"), "text");
        assert!(!subtitle.exists());

        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.undone, 1);
        assert_eq!(fs::read_to_string(&subtitle).expect("back"), "text");
        assert!(!moved.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_then_undo_restores_organized_at_snapshot() {
        let root = temp_root("exec-undo-org");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        // Pre-mark organized so undo must restore (not blindly clear)
        {
            let guard = db.lock().expect("lock");
            guard.mark_file_organized(id).expect("mark");
            assert!(file_has_organized_at_col(&guard, id));
        }
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let dest = PathBuf::from(
            &exec
                .items
                .iter()
                .find(|i| i.status == "moved")
                .unwrap()
                .dst_path,
        );

        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.undone, 1);
        assert!(src.is_file());
        assert!(!dest.is_file());
        {
            let guard = db.lock().expect("lock");
            assert!(
                file_has_organized_at_col(&guard, id),
                "undo must restore pre-batch organized_at"
            );
            let item = undo.items.iter().find(|i| i.status == "undone").unwrap();
            assert!(item.src_organized_at.is_some());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_then_undo_clears_organized_at_when_unset_before() {
        let root = temp_root("exec-undo-clear");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        {
            let guard = db.lock().expect("lock");
            assert!(!file_has_organized_at_col(&guard, id));
        }
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.undone, 1);
        {
            let guard = db.lock().expect("lock");
            assert!(
                !file_has_organized_at_col(&guard, id),
                "undo must clear when pre-batch organized_at was null"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// Undo on its own thread: a lock taken twice would hang the test run
    fn undo_or_panic_when_stuck(db: &Arc<Mutex<Database>>) -> OrganizeUndoResult {
        let (tx, rx) = std::sync::mpsc::channel();
        let db = Arc::clone(db);
        std::thread::spawn(move || {
            let _ = tx.send(undo_last_organize_batch(&db, None));
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("undo is stuck")
            .expect("undo")
    }

    fn organize_one(label: &str) -> (PathBuf, Arc<Mutex<Database>>, PathBuf, i64) {
        let root = temp_root(label);
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        (root, db, src, id)
    }

    #[test]
    fn undo_is_refused_when_another_row_holds_the_original_path() {
        let (root, db, src, _) = organize_one("undo-occupied-row");
        // Imported later under the old name, then deleted in Explorer: only the row is left
        db.lock().unwrap().insert_file(src.to_str().unwrap(), 5, None).expect("insert");
        let undo = undo_or_panic_when_stuck(&db);
        assert_eq!(undo.undone, 0);
        assert!(!src.exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// A row whose file was deleted outside the app keeps its data but not the path
    #[test]
    fn a_missing_files_row_blocks_neither_organize_nor_undo() {
        let root = temp_root("stale-row");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        let id = seed_file(&db, &src, "T");
        let mut settings = AppSettings::default();
        settings.organize_output_root = root.join("lib").to_string_lossy().to_string();
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let dest = preview.items[0].dst_path.clone();
        let add_missing = |path: &str| {
            let guard = db.lock().unwrap();
            let gone = guard.insert_file(path, 5, None).unwrap();
            guard.set_file_rating(gone, Some(4)).unwrap();
            guard.update_file_status(gone, crate::file_status::missing).unwrap();
            gone
        };

        let gone = add_missing(&dest);
        let exec =
            execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).expect("exec");
        assert_eq!((exec.moved, exec.skipped, exec.failed), (1, 0, 0), "{:?}", exec.items);
        assert!(Path::new(&dest).is_file());

        let gone_too = add_missing(src.to_str().unwrap());
        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.undone, 1);
        assert!(src.is_file());

        let guard = db.lock().unwrap();
        for id in [gone, gone_too] {
            let row = guard.get_file_by_id(id).unwrap();
            assert_eq!(row.status, crate::file_status::missing);
            assert_eq!(row.rating, Some(4), "its data stays");
            assert!(row.path.contains("#displaced-"), "{}", row.path);
        }
        drop(guard);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_is_refused_when_the_file_row_is_gone() {
        let (root, db, _, id) = organize_one("undo-row-gone");
        db.lock()
            .unwrap()
            .conn
            .execute_batch(&format!(
                "PRAGMA foreign_keys = OFF; DELETE FROM Files WHERE id = {id};"
            ))
            .unwrap();
        assert_eq!(undo_or_panic_when_stuck(&db).undone, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn organized_file_can_be_deleted_with_batch_items() {
        let root = temp_root("delete-organized");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        {
            let guard = db.lock().expect("lock");
            guard.delete_file_record(id).expect("delete organized file");
            let items = guard
                .list_organize_batch_items(exec.batch_id)
                .expect("items");
            assert!(
                items[0].file_id.is_none(),
                "ON DELETE SET NULL must null file_id"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn file_deleted_after_preview_batch_still_executes() {
        let root = temp_root("delete-after-preview");
        let db = open_db(&root);
        let src_keep = root.join("inbox").join("keep.mp4");
        let src_gone = root.join("inbox").join("gone.mp4");
        fs::create_dir_all(src_keep.parent().unwrap()).expect("mkdir");
        let id_keep = seed_file(&db, &src_keep, "Keep");
        let id_gone = seed_file(&db, &src_gone, "Gone");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview =
            preview_batch_organize(&db, &settings, Some(vec![id_keep, id_gone])).expect("preview");
        let plans = plans_from_preview(&preview);
        assert_eq!(plans.len(), 2);
        {
            let guard = db.lock().expect("lock");
            guard.delete_file_record(id_gone).expect("delete");
        }
        let _ = fs::remove_file(&src_gone);

        let exec = execute_batch_organize(&db, &settings, plans, None).expect("exec");
        assert_eq!(exec.moved, 1, "keep file still moves");
        assert!(
            exec.skipped + exec.plan_changed >= 1,
            "deleted file must not abort batch: {:?}",
            exec.items
        );
        let gone_item = exec
            .items
            .iter()
            .find(|i| {
                i.dst_path.contains("Gone")
                    || i.src_path.contains("gone")
                    || (i.file_id.is_none() && i.status == "skipped")
            })
            .expect("gone item");
        assert!(
            gone_item.file_id.is_none(),
            "deleted file must insert with null file_id: {gone_item:?}"
        );
        assert_ne!(
            gone_item.status, "moved",
            "deleted file must not move: {gone_item:?}"
        );
        {
            let guard = db.lock().unwrap();
            assert!(guard.get_file_by_id(id_keep).is_ok());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_finalize_fail_with_pending_leaves_undoing() {
        let root = temp_root("undo-pending");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        // Unset before batch: recover MarkNow would leave organized_at=now unless
        // reconcile restores the NULL snapshot when undoing → undone.
        {
            let guard = db.lock().expect("lock");
            assert!(!file_has_organized_at_col(&guard, id));
        }
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let moved = exec.items.iter().find(|i| i.status == "moved").unwrap();
        let dest = PathBuf::from(&moved.dst_path);
        assert!(
            moved.src_organized_at.is_none(),
            "pre-batch organized_at was null"
        );
        {
            let guard = db.lock().expect("lock");
            assert!(
                file_has_organized_at_col(&guard, id),
                "forward move MarkNow sets organized_at"
            );
        }

        // FS restores to src, heal never runs → pending left set (mirrors crash mid-undo)
        finalize_move_fault::arm_fail_after_fs_leave_pending();
        let undo = undo_last_organize_batch(&db, None).expect("undo");
        finalize_move_fault::clear();

        assert_eq!(undo.undone, 0);
        assert_eq!(undo.refused, 0);
        assert!(
            undo.items.iter().any(|i| i.status == "undoing"),
            "pending present → leave undoing, got {:?}",
            undo.items
        );
        assert!(src.is_file(), "file restored on disk");
        assert!(!dest.is_file());
        {
            let guard = db.lock().expect("lock");
            assert!(
                guard.get_pending_move_to(id).unwrap().is_some(),
                "pending must remain for recover/reconcile"
            );
            // Files.path still at dest until recover heals
            let file = guard.get_file_by_id(id).unwrap();
            assert_eq!(
                path_template::normalize_db_path(&file.path),
                path_template::normalize_db_path(dest.to_str().unwrap())
            );
        }

        // Startup path: recover (MarkNow) then reconcile → undone + restore snapshot
        let n = recover_pending_moves(&db).expect("recover");
        assert_eq!(n, 1);
        {
            let guard = db.lock().expect("lock");
            assert!(
                file_has_organized_at_col(&guard, id),
                "recover MarkNow leaves organized_at set until reconcile restores"
            );
        }
        let reconciled = reconcile_organize_batches_after_recovery(&db).expect("reconcile");
        assert!(reconciled >= 1);
        {
            let guard = db.lock().expect("lock");
            let items = guard.list_organize_batch_items(exec.batch_id).unwrap();
            assert_eq!(items[0].status, "undone");
            let file = guard.get_file_by_id(id).unwrap();
            assert_eq!(
                path_template::normalize_db_path(&file.path),
                path_template::normalize_db_path(src.to_str().unwrap())
            );
            assert!(
                !file_has_organized_at_col(&guard, id),
                "reconcile undoing→undone must restore src_organized_at (NULL), not leave MarkNow"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reconcile_undoing_to_undone_restores_nonnull_src_organized_at() {
        // Pair with undo_finalize_fail_with_pending_leaves_undoing (NULL snapshot).
        // MarkNow uses COALESCE so a still-set organized_at would hide Restore(Some);
        // clear before recover so MarkNow writes a fresh value, then reconcile must
        // put the exact non-null src_organized_at back.
        let root = temp_root("undo-pending-org");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let snapshot = {
            let guard = db.lock().expect("lock");
            guard.mark_file_organized(id).expect("mark");
            let ts = guard
                .get_file_organized_at(id)
                .expect("read")
                .expect("pre-batch organized_at must be non-null");
            assert!(file_has_organized_at_col(&guard, id));
            ts
        };
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let moved = exec.items.iter().find(|i| i.status == "moved").unwrap();
        let dest = PathBuf::from(&moved.dst_path);
        assert_eq!(
            moved.src_organized_at.as_deref(),
            Some(snapshot.as_str()),
            "batch item must snapshot the pre-batch organized_at"
        );

        finalize_move_fault::arm_fail_after_fs_leave_pending();
        let undo = undo_last_organize_batch(&db, None).expect("undo");
        finalize_move_fault::clear();

        assert_eq!(undo.undone, 0);
        assert!(
            undo.items.iter().any(|i| i.status == "undoing"),
            "pending present → leave undoing, got {:?}",
            undo.items
        );
        assert!(src.is_file(), "file restored on disk");
        assert!(!dest.is_file());

        {
            let guard = db.lock().expect("lock");
            guard
                .clear_file_organized_at(id)
                .expect("clear before recover");
            assert!(!file_has_organized_at_col(&guard, id));
        }

        let n = recover_pending_moves(&db).expect("recover");
        assert_eq!(n, 1);
        {
            let guard = db.lock().expect("lock");
            assert!(
                file_has_organized_at_col(&guard, id),
                "recover MarkNow leaves organized_at set until reconcile restores"
            );
        }

        let reconciled = reconcile_organize_batches_after_recovery(&db).expect("reconcile");
        assert!(reconciled >= 1);
        {
            let guard = db.lock().expect("lock");
            let items = guard.list_organize_batch_items(exec.batch_id).unwrap();
            assert_eq!(items[0].status, "undone");
            let file = guard.get_file_by_id(id).unwrap();
            assert_eq!(
                path_template::normalize_db_path(&file.path),
                path_template::normalize_db_path(src.to_str().unwrap())
            );
            let restored = guard
                .get_file_organized_at(id)
                .expect("read")
                .expect("reconcile must restore non-null src_organized_at");
            assert_eq!(
                restored, snapshot,
                "reconcile undoing→undone must restore exact non-null src_organized_at"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_permanent_failure_not_latest_undoable() {
        let root = temp_root("undo-permanent");
        let db = open_db(&root);
        let src = root.join("inbox").join("a.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Alpha");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1);
        let dest = {
            let guard = db.lock().unwrap();
            PathBuf::from(guard.get_file_by_id(id).unwrap().path)
        };
        // Permanent: remove destination file so undo cannot reverse
        fs::remove_file(&dest).expect("rm dest");

        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.refused, 1);
        assert!(!undo.can_retry);
        assert!(
            undo.items.iter().any(|i| i.status == "undo_failed"),
            "expected undo_failed got {:?}",
            undo.items
        );
        {
            let guard = db.lock().unwrap();
            assert!(
                guard.latest_undoable_organize_batch().unwrap().is_none(),
                "permanent failure must not stay latest undoable"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_after_partial_failure_only_reverses_moved() {
        let root = temp_root("partial-fail");
        let db = open_db(&root);
        let src_ok = root.join("inbox").join("ok.mp4");
        let src_bad = root.join("inbox").join("bad.mp4");
        fs::create_dir_all(src_ok.parent().unwrap()).expect("mkdir");
        let id_ok = seed_file(&db, &src_ok, "OkTitle");
        let id_bad = seed_file(&db, &src_bad, "BadTitle");
        let bad_dest = root.join("inbox").join("out").join("BadTitle.mp4");
        fs::create_dir_all(bad_dest.parent().unwrap()).expect("mkdir");
        fs::write(&bad_dest, b"occupant").expect("occupant");
        let settings = settings_with_template("out/{{title}}.{{ext}}");

        let preview =
            preview_batch_organize(&db, &settings, Some(vec![id_ok, id_bad])).expect("preview");
        assert_eq!(
            preview
                .items
                .iter()
                .find(|i| i.file_id == id_bad)
                .map(|i| i.outcome.as_str()),
            Some(OUTCOME_COLLISION)
        );

        // Only move-outcome plans are confirmed; collision stays out of the batch
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 1, "only ok file moves");
        assert!(src_bad.is_file(), "failed/skipped source stays");

        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.undone, 1);
        assert_eq!(undo.refused, 0);
        assert!(src_ok.is_file());
        assert!(src_bad.is_file(), "skipped item must stay put");
        let _ = fs::remove_dir_all(&root);
    }

    /// Without FFmpeg the file cannot be compared, which says nothing about it
    #[test]
    fn undo_that_cannot_compare_fingerprints_can_always_be_retried() {
        let root = temp_root("undo-no-ffmpeg");
        let db = open_db(&root);
        let src = root.join("inbox").join("one.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "One");
        let hash = "0123456789abcdef";
        db.lock().unwrap().update_file_phash(id, hash).expect("phash");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).expect("preview");
        execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).expect("exec");
        assert!(!src.exists());

        for _ in 0..=MAX_ORGANIZE_UNDO_ATTEMPTS {
            let undo = undo_last_organize_batch(&db, None).expect("undo");
            assert_eq!((undo.undone, undo.refused), (0, 1));
            assert!(undo.can_retry, "{:?}", undo.items);
        }
        pipeline::heal_identity_override::arm_dest_phash(hash);
        assert_eq!(undo_last_organize_batch(&db, None).expect("undo").undone, 1);
        assert!(src.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    /// An unplugged drive says nothing about the files on it
    #[test]
    fn undo_waits_for_an_unplugged_drive() {
        let root = temp_root("undo-unplugged");
        let db = open_db(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        let src = from.join("inbox").join("one.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        let id = seed_file(&db, &src, "One");
        let mut settings = settings_with_template("lib/{{title}}.{{ext}}");
        settings.organize_output_root = to.to_string_lossy().to_string();
        let preview = preview_batch_organize(&db, &settings, Some(vec![id])).unwrap();
        execute_batch_organize(&db, &settings, plans_from_preview(&preview), None).unwrap();
        assert!(!src.exists());

        let away = root.join("away");
        for drive in [&to, &from] {
            fs::rename(drive, &away).unwrap();
            // Nothing can be created where the drive was
            fs::write(drive, "").unwrap();
            for _ in 0..=MAX_ORGANIZE_UNDO_ATTEMPTS {
                let undo = undo_last_organize_batch(&db, None).unwrap();
                assert_eq!((undo.undone, undo.refused), (0, 1));
                assert!(undo.can_retry, "{drive:?} {:?}", undo.items);
                assert!(undo.items[0].error.as_deref().unwrap().contains("硬碟"));
            }
            fs::remove_file(drive).unwrap();
            fs::rename(&away, drive).unwrap();
        }
        assert_eq!(undo_last_organize_batch(&db, None).unwrap().undone, 1);
        assert!(src.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_refuses_size_mismatch_and_continues_with_retry_hint() {
        let root = temp_root("undo-refuse");
        let db = open_db(&root);
        let src1 = root.join("inbox").join("one.mp4");
        let src2 = root.join("inbox").join("two.mp4");
        fs::create_dir_all(src1.parent().unwrap()).expect("mkdir");
        let id1 = seed_file(&db, &src1, "One");
        let id2 = seed_file(&db, &src2, "Two");
        let settings = settings_with_template("lib/{{title}}.{{ext}}");

        let preview =
            preview_batch_organize(&db, &settings, Some(vec![id1, id2])).expect("preview");
        let exec = execute_batch_organize(&db, &settings, plans_from_preview(&preview), None)
            .expect("exec");
        assert_eq!(exec.moved, 2);

        let dest1 = {
            let guard = db.lock().expect("lock");
            PathBuf::from(guard.get_file_by_id(id1).unwrap().path)
        };
        fs::write(&dest1, b"tampered-different-size!!!!").expect("tamper");

        let undo = undo_last_organize_batch(&db, None).expect("undo");
        assert_eq!(undo.refused, 1);
        assert_eq!(undo.undone, 1);
        assert!(undo.can_retry, "refused items remain retryable");
        assert!(undo.hint.is_some());
        assert!(dest1.is_file(), "refused file stays at dest");
        {
            let guard = db.lock().expect("lock");
            let logs = guard.list_error_logs(20).expect("logs");
            assert!(
                logs.iter().any(|l| l.category == "batch_undo"),
                "expected ErrorLog for refused undo got {logs:?}"
            );
            assert!(
                guard.latest_undoable_organize_batch().unwrap().is_some(),
                "undo_refused batch stays undoable for retry"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crash_mid_batch_recovers_via_pending_and_reconcile() {
        let root = temp_root("crash-mid");
        let db = open_db(&root);
        let src = root.join("inbox").join("crash.mp4");
        fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
        let id = seed_file(&db, &src, "Crash");
        let dest = root.join("lib").join("Crash.mp4");
        fs::create_dir_all(dest.parent().unwrap()).expect("mkdir dest");

        let batch_id = {
            let guard = db.lock().expect("lock");
            let batch_id = guard
                .create_organize_batch("executing", Some("crash test"))
                .expect("batch");
            guard
                .insert_organize_batch_item(
                    batch_id,
                    &NewOrganizeBatchItem {
                        file_id: Some(id),
                        src_path: src.to_str().unwrap(),
                        dst_path: dest.to_str().unwrap(),
                        size: fs::metadata(&src).unwrap().len(),
                        phash: None,
                        status: "moving",
                        collision: None,
                        src_organized_at: None,
                    },
                )
                .expect("item");
            let fs_id = path_template::read_fs_file_id(&src).ok().flatten();
            guard
                .set_pending_move_to(id, dest.to_str().unwrap(), fs_id)
                .expect("pending");
            fs::rename(&src, &dest).expect("rename");
            batch_id
        };

        let n = recover_pending_moves(&db).expect("recover");
        assert_eq!(n, 1);
        let reconciled = reconcile_organize_batches_after_recovery(&db).expect("reconcile");
        assert!(reconciled >= 1);
        {
            let guard = db.lock().expect("lock");
            let file = guard.get_file_by_id(id).expect("file");
            assert_eq!(
                path_template::normalize_db_path(&file.path),
                path_template::normalize_db_path(dest.to_str().unwrap())
            );
            assert!(
                guard.get_pending_move_to(id).unwrap().is_none(),
                "pending must be cleared after recover"
            );
            let items = guard.list_organize_batch_items(batch_id).expect("items");
            assert_eq!(items[0].status, "moved");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn schema_v8_tables_exist_on_fresh_db() {
        let root = temp_root("schema-v8");
        let db = open_db(&root);
        let guard = db.lock().expect("lock");
        assert_eq!(
            guard.read_user_version().unwrap(),
            crate::database::current_schema_user_version()
        );
        let batch = guard.create_organize_batch("completed", None).unwrap();
        assert!(batch > 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn error_preview_does_not_use_empty_src_path() {
        let root = temp_root("error-src");
        let db = open_db(&root);
        let settings = settings_with_template("lib/{{title}}.{{ext}}");
        let preview = preview_batch_organize(&db, &settings, Some(vec![999_999])).expect("preview");
        assert_eq!(preview.items[0].outcome, OUTCOME_ERROR);
        assert!(!preview.items[0].src_path.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn draft_v8_schema_is_rebuilt_on_open() {
        let root = temp_root("v8-rebuild");
        let path = root.join("legacy.db");
        {
            let conn = rusqlite::Connection::open(&path).expect("open");
            conn.execute_batch(
                "
                PRAGMA foreign_keys = ON;
                CREATE TABLE Files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    size INTEGER NOT NULL,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    phash TEXT,
                    status TEXT NOT NULL DEFAULT 'ready',
                    organized_at DATETIME,
                    pending_move_to TEXT,
                    pending_source_vol INTEGER,
                    pending_source_idx INTEGER
                );
                CREATE TABLE Metadata (
                    file_id INTEGER PRIMARY KEY,
                    title TEXT,
                    studio TEXT,
                    release_date TEXT,
                    summary TEXT,
                    cover_image TEXT,
                    sprite_sheet_path TEXT,
                    source_type TEXT,
                    FOREIGN KEY(file_id) REFERENCES Files(id)
                );
                CREATE TABLE Tags (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    category TEXT,
                    UNIQUE(name, category)
                );
                CREATE TABLE FileTags (
                    file_id INTEGER,
                    tag_id INTEGER,
                    confidence FLOAT DEFAULT 1.0,
                    PRIMARY KEY (file_id, tag_id),
                    FOREIGN KEY(file_id) REFERENCES Files(id),
                    FOREIGN KEY(tag_id) REFERENCES Tags(id)
                );
                CREATE TABLE ErrorLog (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    category TEXT NOT NULL,
                    file_id INTEGER,
                    path TEXT,
                    message TEXT NOT NULL,
                    detail TEXT
                );
                CREATE TABLE Jobs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    status TEXT NOT NULL,
                    type TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    attempts INTEGER NOT NULL DEFAULT 0,
                    max_attempts INTEGER NOT NULL DEFAULT 3,
                    error TEXT,
                    retryable INTEGER NOT NULL DEFAULT 1,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                );
                CREATE TABLE SuspectedDuplicates (
                    file_id INTEGER PRIMARY KEY,
                    keeper_id INTEGER NOT NULL,
                    distance INTEGER NOT NULL,
                    resolution TEXT NOT NULL DEFAULT 'pending',
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    FOREIGN KEY(file_id) REFERENCES Files(id),
                    FOREIGN KEY(keeper_id) REFERENCES Files(id)
                );
                CREATE TABLE OrganizeBatches (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    status TEXT NOT NULL DEFAULT 'executing',
                    note TEXT
                );
                CREATE TABLE OrganizeBatchItems (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    batch_id INTEGER NOT NULL,
                    file_id INTEGER NOT NULL,
                    src_path TEXT NOT NULL,
                    dst_path TEXT NOT NULL,
                    size INTEGER NOT NULL,
                    phash TEXT,
                    status TEXT NOT NULL DEFAULT 'planned',
                    collision TEXT,
                    error TEXT,
                    FOREIGN KEY (batch_id) REFERENCES OrganizeBatches(id)
                );
                INSERT INTO Files (id, path, size) VALUES (1, '/tmp/x.mp4', 1);
                INSERT INTO OrganizeBatches (id, status) VALUES (1, 'completed');
                INSERT INTO OrganizeBatchItems
                    (batch_id, file_id, src_path, dst_path, size, status)
                    VALUES (1, 1, '/a', '/b', 1, 'moved');
                PRAGMA user_version = 8;
                ",
            )
            .expect("seed draft v8");
        }
        let db = Database::new(path.to_str().unwrap()).expect("open repair");
        let batch = db.get_organize_batch(1).expect("batch");
        assert_eq!(batch.status, "completed");
        let items = db.list_organize_batch_items(1).expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, "moved");
        assert_eq!(items[0].src_path, "/a");
        assert_eq!(items[0].dst_path, "/b");
        // Draft rows lacked src_organized_at; rebuild copies NULL (cannot invent a snapshot)
        assert!(items[0].src_organized_at.is_none());
        assert_eq!(items[0].file_id, Some(1));
        // After rebuild, deleting the Files row must succeed (ON DELETE SET NULL)
        db.delete_file_record(1).expect("delete must succeed");
        let items = db.list_organize_batch_items(1).expect("items");
        assert!(
            items[0].file_id.is_none(),
            "rebuild must use ON DELETE SET NULL"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preview_lists_the_output_folder_once_and_leaves_the_database_free() {
        let root = temp_root("once");
        let db = open_db(&root);
        let ids: Vec<i64> = (0..6)
            .map(|n| seed_file(&db, &root.join(format!("{n}.mp4")), &format!("Title {n}")))
            .collect();
        let mut settings = settings_with_template("{{studio}}/{{title}}.{{ext}}");
        let out = root.join("library");
        fs::create_dir_all(&out).expect("mkdir");
        settings.organize_output_root = out.to_string_lossy().to_string();
        let exclude = |dir: &str| root.join(dir).to_string_lossy().to_string();
        settings.organize_exclude_paths = vec![exclude("no"), exclude("never")];
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let (count, seen) = (std::rc::Rc::clone(&asked), Arc::clone(&db));
        let preview = crate::file_open::disk_hook::during(
            move || {
                assert!(seen.try_lock().is_ok(), "locked while asking the disk");
                count.set(count.get() + 1);
            },
            || preview_batch_organize(&db, &settings, Some(ids)).expect("preview"),
        );
        assert_eq!(preview.move_count, 6);
        assert_eq!(asked.get() % 6, 2 + 1, "both exclude folders and the output folder once");
        let _ = fs::remove_dir_all(&root);
    }
}
