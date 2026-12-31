//! Background task queue with bounded concurrency and per-file serial ordering.
//!
//! # Policy (documented choice)
//! - **Concurrency**: default `2` workers (env `IDAM_QUEUE_CONCURRENCY`, clamped ≥1).
//!   Small parallel pool keeps scrape/ffmpeg from stampeding while still overlapping
//!   I/O across different files.
//! - **Same-file serial**: at most one running job per `file_id`. Pending jobs for
//!   that file stay queued until the active one finishes (FIFO). This preserves
//!   phash → pipeline ordering when both are enqueued for the same ingest.
//! - **Dispatch**: each worker wake takes **exactly one** job via [`Scheduler::dispatch_one`].
//!   Jobs are marked `Running` only when a worker actually claims them.
//! - **Failures**: jobs are marked `Failed` with an error string and `retryable`
//!   flag; errors are never swallowed. Auto-retry requeues while attempts remain
//!   then marks failed + ErrorLog. Manual [`TaskQueue::retry`] resets the attempt
//!   count so operators can try again after exhaustion. Abort / stop_flag →
//!   `Cancelled`, not retry.
//! - Pipeline still honors scrape_failed / PathSuppression / stop_flag from #19/#23.
//!
//! # `completed_with_errors` vs queue Failed / retry
//! Pipeline step events may end with UI status `completed_with_errors` (chain ran
//! to the end but some steps pushed into `PipelineResult.errors`, e.g. scrape
//! failed then move/preview still attempted). The queue maps that to job state
//! **`Failed` + `retryable`** so the operator can retry without inventing success.
//! On each Pipeline run (including retry) options are re-softened from DB via
//! [`pipeline::options_without_lock`] so already-scraped / already-previewed work is
//! skipped. A job whose only error is the scrape ends as `Failed` after that attempt and
//! waits for a manual retry; automatic retries of other steps do not ask the sources again.
//!
//! # Settings
//! While the settings cannot be read, pipeline jobs stay `queued` without using up an
//! attempt and the queue looks again every few seconds. Phash jobs go on.
//!
//! # Durability (#34)
//! Jobs are persisted in the SQLite `Jobs` table. Enqueue and every status
//! change are written to DB **before** the matching `task-queue-progress` event
//! is emitted. On startup recovery (after DB init, before workers start), rows
//! with status `running` are reset to `queued` and reloaded. Issue wording
//! "pending" maps to the in-memory / DB status `queued` (no translation layer).
//! Terminal history is pruned in both memory and DB (`max_terminal_jobs`).
//! Malformed payloads load as `failed` + ErrorLog rather than panicking.

use crate::database::Database;
use crate::moving::{self, Work};
use crate::path_suppression::PathSuppression;
use crate::pipeline::{self, PipelineOptions};
use crate::scanner::{self, PhashJob};
use crate::settings::{
    clamp_queue_concurrency, clamp_queue_max_attempts, resolve_queue_concurrency,
    resolve_queue_max_attempts, AppSettings,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[allow(non_upper_case_globals)]
const queue_event_name: &str = "task-queue-progress";

#[allow(non_upper_case_globals)]
const error_log_category_queue: &str = "queue";

/// Told for a job that would have moved its video when the settings were reset
#[allow(non_upper_case_globals)]
const stopped_by_reset: &str = "設定已重設，影片還在原位。請先重新設定，再重試";

/// Cap retained terminal jobs (succeeded / failed / cancelled) to bound memory.
/// Failures that can be retried do not count: only the user can bring them back
#[allow(non_upper_case_globals)]
pub const max_terminal_jobs: usize = 200;

/// Before the queue looks again whether the settings can be read
#[allow(non_upper_case_globals)]
const settings_retry_delay: Duration = Duration::from_secs(5);

/// What the queue can run
#[derive(Debug, Clone)]
pub enum JobKind {
    /// Full scrape → move → preview chain
    Pipeline {
        file_id: i64,
        options: PipelineOptions,
    },
    /// Compute and write perceptual hash
    Phash { file_id: i64, path: PathBuf },
}

impl JobKind {
    pub fn file_id(&self) -> i64 {
        match self {
            JobKind::Pipeline { file_id, .. } => *file_id,
            JobKind::Phash { file_id, .. } => *file_id,
        }
    }

    fn moves(&self) -> bool {
        matches!(self, JobKind::Pipeline { options, .. } if options.enable_move)
    }

    pub fn label(&self) -> &'static str {
        match self {
            JobKind::Pipeline { .. } => "pipeline",
            JobKind::Phash { .. } => "phash",
        }
    }

    fn to_payload_json(&self) -> Result<String, String> {
        match self {
            JobKind::Pipeline { file_id, options } => {
                let body = PipelineJobPayload {
                    file_id: *file_id,
                    options: options.clone(),
                };
                serde_json::to_string(&body).map_err(|e| format!("serialize pipeline payload: {e}"))
            }
            JobKind::Phash { file_id, path } => {
                let body = PhashJobPayload {
                    file_id: *file_id,
                    path: path.to_string_lossy().into_owned(),
                };
                serde_json::to_string(&body).map_err(|e| format!("serialize phash payload: {e}"))
            }
        }
    }

    fn from_db(job_type: &str, payload: &str) -> Result<Self, String> {
        match job_type {
            "pipeline" => {
                let body: PipelineJobPayload = serde_json::from_str(payload)
                    .map_err(|e| format!("invalid pipeline payload: {e}"))?;
                Ok(JobKind::Pipeline {
                    file_id: body.file_id,
                    options: body.options,
                })
            }
            "phash" => {
                let body: PhashJobPayload = serde_json::from_str(payload)
                    .map_err(|e| format!("invalid phash payload: {e}"))?;
                Ok(JobKind::Phash {
                    file_id: body.file_id,
                    path: PathBuf::from(body.path),
                })
            }
            other => Err(format!("unknown job type '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PipelineJobPayload {
    file_id: i64,
    options: PipelineOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PhashJobPayload {
    file_id: i64,
    path: String,
}

fn parse_job_state(status: &str) -> Result<JobState, String> {
    match status {
        "queued" => Ok(JobState::Queued),
        "running" => Ok(JobState::Running),
        "succeeded" => Ok(JobState::Succeeded),
        "failed" => Ok(JobState::Failed),
        "cancelled" => Ok(JobState::Cancelled),
        other => Err(format!("unknown job status '{other}'")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Succeeded => "succeeded",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: u64,
    pub kind: JobKind,
    pub state: JobState,
    pub error: Option<String>,
    pub retryable: bool,
    pub attempts: u32,
    pub max_attempts: u32,
    /// Watcher session stop; when set, pipeline/phash abort cooperatively
    pub stop_flag: Option<Arc<AtomicBool>>,
    /// Why an earlier attempt found nothing. Automatic retries do not ask the sources again
    pub failed_scrape: Option<String>,
    /// Set by a reset of the settings while this job may still be waiting for them
    stopped_by_reset: Arc<AtomicBool>,
}

impl JobRecord {
    /// The same condition is in `Database::prune_terminal_jobs`
    fn waits_for_retry(&self) -> bool {
        self.state == JobState::Failed && self.retryable
    }

    /// Queued or running. A cancelled job stays queued until its turn, but does nothing then
    fn will_run(&self) -> bool {
        let cancelled = || self.stop_flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst));
        self.state == JobState::Running || (self.state == JobState::Queued && !cancelled())
    }

    fn was_stopped(&self) -> bool {
        self.stopped_by_reset.load(Ordering::SeqCst)
    }
}

/// Frontend / observer payload (extends progress surface alongside pipeline events)
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQueueProgressEvent {
    pub job_id: u64,
    pub file_id: i64,
    pub kind: String,
    pub state: String,
    pub attempt: u32,
    pub message: Option<String>,
    pub retryable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQueueStatus {
    pub concurrency: usize,
    pub pending: usize,
    pub running: usize,
    pub failed: usize,
    pub succeeded: usize,
    pub jobs: Vec<TaskQueueJobView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQueueJobView {
    pub job_id: u64,
    pub file_id: i64,
    pub kind: String,
    pub state: String,
    pub attempt: u32,
    pub max_attempts: u32,
    pub error: Option<String>,
    pub retryable: bool,
    /// Its video was about to be moved when the settings were reset
    pub stopped_by_reset: bool,
}

/// What [`TaskQueue::stop_moves_before_reset`] changed, to undo it when the reset fails
pub struct StoppedMoves {
    queued: Vec<u64>,
    running: Vec<u64>,
    /// The waiting jobs in their order before
    pending: VecDeque<u64>,
}

impl StoppedMoves {
    /// Waiting jobs that were stopped
    pub fn count(&self) -> usize {
        self.queued.len()
    }
}

/// Pure scheduler: concurrency limit + same-file serial + failure bookkeeping
#[derive(Debug)]
pub struct Scheduler {
    concurrency: usize,
    /// The settings could not be read: no pipeline job starts before this
    pipelines_wait_until: Option<Instant>,
    next_id: u64,
    /// FIFO of job ids waiting to run
    pending: VecDeque<u64>,
    jobs: HashMap<u64, JobRecord>,
    /// Job id to file id, so a place is freed even when the job itself is gone
    running: HashMap<u64, i64>,
    /// file_ids that currently have a running job
    running_files: HashSet<i64>,
    /// Restores in progress; no job starts meanwhile
    paused: bool,
}

impl Scheduler {
    pub fn new(concurrency: usize) -> Self {
        Self {
            concurrency: concurrency.max(1),
            pipelines_wait_until: None,
            next_id: 1,
            pending: VecDeque::new(),
            jobs: HashMap::new(),
            running: HashMap::new(),
            running_files: HashSet::new(),
            paused: false,
        }
    }

    pub fn concurrency(&self) -> usize {
        self.concurrency
    }

    /// Update dispatch concurrency (workers may exceed this and idle) (#96)
    pub fn set_concurrency(&mut self, concurrency: usize) {
        self.concurrency = concurrency.max(1);
    }

    #[cfg(test)]
    pub fn enqueue(
        &mut self,
        kind: JobKind,
        stop_flag: Option<Arc<AtomicBool>>,
        max_attempts: u32,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.ingest_record(JobRecord {
            id,
            kind,
            state: JobState::Queued,
            error: None,
            retryable: true,
            attempts: 0,
            max_attempts: max_attempts.max(1),
            stop_flag,
            failed_scrape: None,
            stopped_by_reset: Arc::default(),
        });
        id
    }

    /// Load or adopt a job with a durable id (from SQLite `Jobs.id`)
    pub fn ingest_record(&mut self, record: JobRecord) {
        let id = record.id;
        self.next_id = self.next_id.max(id.saturating_add(1));
        if record.state == JobState::Queued {
            if !self.pending.iter().any(|p| *p == id) {
                self.pending.push_back(id);
            }
        } else if record.state == JobState::Running {
            self.running.insert(id, record.kind.file_id());
            self.running_files.insert(record.kind.file_id());
        }
        self.jobs.insert(id, record);
    }

    #[cfg(test)]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    pub fn running_len(&self) -> usize {
        self.running.len()
    }

    pub fn get(&self, id: u64) -> Option<&JobRecord> {
        self.jobs.get(&id)
    }

    #[cfg(test)]
    pub fn failed_ids(&self) -> Vec<u64> {
        self.jobs
            .values()
            .filter(|j| j.state == JobState::Failed)
            .map(|j| j.id)
            .collect()
    }

    /// True when any job for this file is already Queued or Running
    pub fn has_active_job(&self, file_id: i64) -> bool {
        self.jobs.values().any(|j| j.kind.file_id() == file_id && j.will_run())
    }

    /// True when a pipeline job for this file is already Queued or Running
    pub fn has_active_pipeline(&self, file_id: i64) -> bool {
        self.jobs.values().any(|j| {
            matches!(
                &j.kind,
                JobKind::Pipeline {
                    file_id: fid,
                    ..
                } if *fid == file_id
            ) && j.will_run()
        })
    }

    /// Failed pipeline jobs of the same file that wait for a retry by hand, but do nothing
    /// that `new` does not do as well
    fn replaced_by(&self, new: &JobKind) -> Vec<u64> {
        let JobKind::Pipeline { file_id, options } = new else {
            return Vec::new();
        };
        let covered = |kind: &JobKind| {
            matches!(kind, JobKind::Pipeline { file_id: id, options: old }
                if id == file_id && options.covers(old))
        };
        self.jobs
            .values()
            .filter(|j| j.waits_for_retry() && covered(&j.kind))
            .map(|j| j.id)
            .collect()
    }

    /// `replaced` was noted a moment ago: one of them can have been retried since
    fn ingest_instead_of(&mut self, record: JobRecord, replaced: &[u64]) {
        for id in replaced {
            if self.jobs.get(id).is_some_and(JobRecord::waits_for_retry) {
                self.jobs.remove(id);
            }
        }
        self.ingest_record(record);
    }

    /// The settings are about to be reset: no job that waits for them may move a video by
    /// the default rules. The queued ones fail and are open to a retry, the running ones look
    /// at their flag once they have the settings
    fn stop_moves(&mut self) -> StoppedMoves {
        let (mut queued, mut running) = (Vec::new(), Vec::new());
        let pending = self.pending.clone();
        for job in self.jobs.values_mut().filter(|j| j.kind.moves()) {
            match job.state {
                JobState::Queued => {
                    job.state = JobState::Failed;
                    job.error = Some(stopped_by_reset.to_string());
                    job.retryable = true;
                    queued.push(job.id);
                }
                JobState::Running => {
                    job.stopped_by_reset.store(true, Ordering::SeqCst);
                    running.push(job.id);
                }
                _ => {}
            }
        }
        let stopped: HashSet<&u64> = queued.iter().collect();
        self.pending.retain(|id| !stopped.contains(id));
        StoppedMoves { queued, running, pending }
    }

    fn records<'a>(&self, ids: impl Iterator<Item = &'a u64>) -> Vec<JobRecord> {
        ids.filter_map(|id| self.jobs.get(id).cloned()).collect()
    }

    fn undo_stop(&mut self, stopped: &StoppedMoves) {
        let is_stopped = |job: &JobRecord| {
            job.waits_for_retry() && job.error.as_deref() == Some(stopped_by_reset)
        };
        let mut order = stopped.pending.clone();
        for id in &stopped.running {
            let Some(job) = self.jobs.get_mut(id) else { continue };
            job.stopped_by_reset.store(false, Ordering::SeqCst);
            if is_stopped(job) {
                // It ended meanwhile, and only for this. As in `put_back`
                job.attempts = job.attempts.saturating_sub(1);
                job.state = JobState::Queued;
                job.error = None;
                order.push_front(*id);
            }
        }
        for id in &stopped.queued {
            if let Some(job) = self.jobs.get_mut(id).filter(|job| is_stopped(job)) {
                job.state = JobState::Queued;
                job.error = None;
            }
        }
        // What came or came back since goes behind them
        let known: HashSet<u64> = order.iter().copied().collect();
        order.extend(self.pending.iter().filter(|id| !known.contains(id)));
        order.retain(|id| self.jobs.get(id).is_some_and(|job| job.state == JobState::Queued));
        self.pending = order;
    }

    /// `wanted` without what the queued and running jobs of this file already do.
    /// Moving uses what scraping found, so one job must do both; the preview stands alone.
    pub fn steps_left(&self, file_id: i64, wanted: &PipelineOptions) -> PipelineOptions {
        let active: Vec<&PipelineOptions> = self
            .jobs
            .values()
            .filter(|j| j.will_run())
            .filter_map(|j| match &j.kind {
                JobKind::Pipeline { file_id: id, options } if *id == file_id => Some(options),
                _ => None,
            })
            .collect();
        let mut left = wanted.clone();
        if active.iter().any(|o| o.enable_preview) {
            left.enable_preview = false;
        }
        if active.iter().any(|o| {
            o.enable_scrape >= wanted.enable_scrape && o.enable_move >= wanted.enable_move
        }) {
            left.enable_scrape = false;
            left.enable_move = false;
        }
        left
    }

    /// Claim **exactly one** eligible job for a worker.
    ///
    /// Marks that job `Running` only when returned. Same-file-blocked jobs stay
    /// `Queued` at the front of the pending list (never orphaned as Running).
    pub fn dispatch_one(&mut self) -> Option<JobRecord> {
        if self.paused || self.running.len() >= self.concurrency {
            return None;
        }

        let no_pipelines = self.pipelines_wait_until.is_some_and(|until| Instant::now() < until);
        let mut skipped = VecDeque::new();
        let mut chosen: Option<JobRecord> = None;

        while let Some(id) = self.pending.pop_front() {
            let Some(job) = self.jobs.get(&id) else {
                continue;
            };
            if job.state != JobState::Queued {
                continue;
            }
            let file_id = job.kind.file_id();
            // A cancelled one only has to be put away
            let waits = no_pipelines
                && matches!(job.kind, JobKind::Pipeline { .. })
                && !job.stop_flag.as_ref().is_some_and(|stop| stop.load(Ordering::SeqCst));
            if waits || self.running_files.contains(&file_id) {
                skipped.push_back(id);
                continue;
            }

            let mut job = self.jobs.remove(&id).expect("job exists");
            job.state = JobState::Running;
            job.attempts = job.attempts.saturating_add(1);
            self.running.insert(id, file_id);
            self.running_files.insert(file_id);
            chosen = Some(job.clone());
            self.jobs.insert(id, job);
            break;
        }

        // Preserve relative order of skipped at the front
        while let Some(id) = skipped.pop_back() {
            self.pending.push_front(id);
        }

        chosen
    }

    pub fn complete_success(&mut self, id: u64) -> Option<(JobRecord, Vec<u64>)> {
        self.finish(id, JobState::Succeeded, None, false)
    }

    pub fn complete_failed(
        &mut self,
        id: u64,
        error: String,
        retryable: bool,
    ) -> Option<(JobRecord, Vec<u64>)> {
        self.finish(id, JobState::Failed, Some(error), retryable)
    }

    pub fn complete_cancelled(
        &mut self,
        id: u64,
        message: Option<String>,
    ) -> Option<(JobRecord, Vec<u64>)> {
        self.finish(id, JobState::Cancelled, message, false)
    }

    fn free_place(&mut self, id: u64) {
        if let Some(file_id) = self.running.remove(&id) {
            self.running_files.remove(&file_id);
        }
    }

    /// The job could not start, which is not its fault: it goes back to its place without
    /// using up an attempt, and no pipeline job starts for a moment
    fn put_back(&mut self, id: u64, reason: String) -> Option<JobRecord> {
        self.pipelines_wait_until = Some(Instant::now() + settings_retry_delay);
        self.free_place(id);
        let job = self.jobs.get_mut(&id)?;
        job.state = JobState::Queued;
        job.error = Some(reason);
        job.attempts = job.attempts.saturating_sub(1);
        self.pending.push_front(id);
        Some(job.clone())
    }

    /// After a retryable failure with attempts remaining, return to `queued`
    pub fn requeue_after_failure(&mut self, id: u64, error: String) -> Option<JobRecord> {
        self.free_place(id);
        let job = self.jobs.get_mut(&id)?;
        if job.state != JobState::Running {
            return None;
        }
        job.state = JobState::Queued;
        job.error = Some(error);
        job.retryable = true;
        self.pending.push_back(id);
        Some(job.clone())
    }

    /// Cancel every job that has not started
    fn cancel_waiting(&mut self, reason: &str) -> Vec<JobRecord> {
        let mut cancelled = Vec::new();
        for id in std::mem::take(&mut self.pending) {
            let Some(job) = self.jobs.get_mut(&id) else {
                continue;
            };
            if job.state == JobState::Queued {
                job.state = JobState::Cancelled;
                job.error = Some(reason.to_string());
                job.retryable = false;
                cancelled.push(job.clone());
            }
        }
        let _ = self.prune_terminal_history();
        cancelled
    }

    fn finish(
        &mut self,
        id: u64,
        state: JobState,
        error: Option<String>,
        retryable: bool,
    ) -> Option<(JobRecord, Vec<u64>)> {
        self.free_place(id);
        let job = self.jobs.get_mut(&id)?;
        job.state = state;
        job.error = error;
        job.retryable = retryable;
        let out = job.clone();
        let pruned = self.prune_terminal_history();
        Some((out, pruned))
    }

    /// Drop oldest terminal jobs when over [`max_terminal_jobs`]; returns removed ids
    fn prune_terminal_history(&mut self) -> Vec<u64> {
        let mut terminal: Vec<u64> = self
            .jobs
            .values()
            .filter(|j| {
                matches!(
                    j.state,
                    JobState::Succeeded | JobState::Failed | JobState::Cancelled
                ) && !j.waits_for_retry()
            })
            .map(|j| j.id)
            .collect();
        if terminal.len() <= max_terminal_jobs {
            return Vec::new();
        }
        terminal.sort_unstable();
        let remove_count = terminal.len() - max_terminal_jobs;
        let mut removed = Vec::with_capacity(remove_count);
        for id in terminal.into_iter().take(remove_count) {
            self.jobs.remove(&id);
            removed.push(id);
        }
        removed
    }

    /// Re-queue a failed retryable job, resetting the attempt count for a fresh run
    pub fn retry(&mut self, id: u64) -> Result<&JobRecord, String> {
        let job = self
            .jobs
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown job id {}", id))?;
        if job.state != JobState::Failed {
            return Err(format!(
                "Job {} is {:?} (only Failed can retry)",
                id,
                job.state.as_str()
            ));
        }
        if !job.retryable {
            return Err(format!("Job {} is not retryable", id));
        }
        // Manual retry always gets a fresh attempt budget (auto-retry may have exhausted)
        job.attempts = 0;
        job.failed_scrape = None;
        job.stopped_by_reset = Arc::default();
        job.state = JobState::Queued;
        job.error = None;
        self.pending.push_back(id);
        Ok(self.jobs.get(&id).expect("job"))
    }

    pub fn status_snapshot(&self) -> TaskQueueStatus {
        let mut pending = 0usize;
        let mut running = 0usize;
        let mut failed = 0usize;
        let mut succeeded = 0usize;
        let mut jobs: Vec<TaskQueueJobView> = self
            .jobs
            .values()
            .map(|j| {
                match j.state {
                    JobState::Queued => pending += 1,
                    JobState::Running => running += 1,
                    JobState::Failed => failed += 1,
                    JobState::Succeeded => succeeded += 1,
                    JobState::Cancelled => {}
                }
                TaskQueueJobView {
                    job_id: j.id,
                    file_id: j.kind.file_id(),
                    kind: j.kind.label().to_string(),
                    state: j.state.as_str().to_string(),
                    attempt: j.attempts,
                    max_attempts: j.max_attempts,
                    error: j.error.clone(),
                    retryable: j.retryable,
                    stopped_by_reset: j.waits_for_retry()
                        && j.error.as_deref() == Some(stopped_by_reset),
                }
            })
            .collect();
        jobs.sort_by_key(|j| j.job_id);
        TaskQueueStatus {
            concurrency: self.concurrency,
            pending,
            running,
            failed,
            succeeded,
            jobs,
        }
    }
}

fn concurrency_from_env_or_default() -> usize {
    resolve_queue_concurrency(None) as usize
}

fn max_attempts_from_env_or_default() -> u32 {
    resolve_queue_max_attempts(None)
}

struct QueueInner {
    scheduler: Scheduler,
}

/// App-managed queue with background workers executing jobs
pub struct TaskQueue {
    inner: Arc<Mutex<QueueInner>>,
    wake: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    /// Shared so re-bind (watcher restart) updates workers without respawning
    suppressions: Arc<Mutex<Arc<PathSuppression>>>,
    app: Mutex<Option<AppHandle>>,
    db: Mutex<Option<Arc<Mutex<Database>>>>,
    /// Startup recovery runs once after DB bind, before workers start
    recovered: AtomicBool,
    /// Last file one-click organize had room for; the next click goes on after it
    pub(crate) last_organized: AtomicI64,
    /// Default max_attempts for newly enqueued jobs (mutable via settings #96)
    max_attempts: AtomicU32,
    /// Injected execute failures for tests (`test-support` / arm_fault)
    execute_fault: Arc<AtomicBool>,
    /// Injected scheduler-retry failure after DB write (`test-support`)
    #[cfg(feature = "test-support")]
    retry_apply_fault: Arc<AtomicBool>,
}

impl TaskQueue {
    pub fn new() -> Self {
        Self::with_options(
            concurrency_from_env_or_default(),
            max_attempts_from_env_or_default(),
        )
    }

    /// Build from persisted settings with env override (#96)
    pub fn from_settings(settings: &crate::settings::AppSettings) -> Self {
        Self::with_options(
            settings.effective_queue_concurrency() as usize,
            settings.effective_queue_max_attempts(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_concurrency(concurrency: usize) -> Self {
        Self::with_options(concurrency, 3)
    }

    pub fn with_options(concurrency: usize, max_attempts: u32) -> Self {
        let concurrency = clamp_queue_concurrency(concurrency as u32) as usize;
        let max_attempts = clamp_queue_max_attempts(max_attempts.max(1));
        Self {
            inner: Arc::new(Mutex::new(QueueInner {
                scheduler: Scheduler::new(concurrency),
            })),
            wake: Arc::new((Mutex::new(()), Condvar::new())),
            shutdown: Arc::new(AtomicBool::new(false)),
            workers: Mutex::new(Vec::new()),
            suppressions: Arc::new(Mutex::new(Arc::new(PathSuppression::default()))),
            app: Mutex::new(None),
            db: Mutex::new(None),
            recovered: AtomicBool::new(false),
            last_organized: AtomicI64::new(0),
            max_attempts: AtomicU32::new(max_attempts),
            execute_fault: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "test-support")]
            retry_apply_fault: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Apply settings-derived concurrency / max attempts (env still wins) (#96)
    pub fn apply_settings_options(
        &self,
        settings: &crate::settings::AppSettings,
    ) -> Result<(), String> {
        let concurrency = settings.effective_queue_concurrency() as usize;
        let max_attempts = settings.effective_queue_max_attempts();
        self.set_options(concurrency, max_attempts)
    }

    /// Update concurrency and max attempts; may spawn extra workers when raised (#96)
    pub fn set_options(&self, concurrency: usize, max_attempts: u32) -> Result<(), String> {
        let concurrency = clamp_queue_concurrency(concurrency as u32) as usize;
        let max_attempts = clamp_queue_max_attempts(max_attempts.max(1));
        self.max_attempts.store(max_attempts, Ordering::SeqCst);
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?;
            guard.scheduler.set_concurrency(concurrency);
        }
        self.ensure_worker_capacity(concurrency)?;
        self.wake_workers();
        Ok(())
    }

    /// Ensure at least `desired` worker threads exist (no-op when workers not started)
    fn ensure_worker_capacity(&self, desired: usize) -> Result<(), String> {
        let mut workers = self
            .workers
            .lock()
            .map_err(|e| format!("queue workers lock: {}", e))?;
        if workers.is_empty() {
            // Workers not started yet; bind_and_start / ensure_workers will use scheduler concurrency
            return Ok(());
        }
        let app = self
            .app
            .lock()
            .map_err(|e| format!("queue app lock: {}", e))?
            .clone();
        let db = self
            .db
            .lock()
            .map_err(|e| format!("queue db lock: {}", e))?
            .clone();
        let (Some(app), Some(db)) = (app, db) else {
            return Ok(());
        };
        while workers.len() < desired {
            let i = workers.len();
            let inner = Arc::clone(&self.inner);
            let wake = Arc::clone(&self.wake);
            let shutdown = Arc::clone(&self.shutdown);
            let app = app.clone();
            let db = Arc::clone(&db);
            let suppressions = Arc::clone(&self.suppressions);
            let execute_fault = Arc::clone(&self.execute_fault);
            let handle = thread::Builder::new()
                .name(format!("dam-task-queue-{}", i))
                .spawn(move || {
                    worker_loop(inner, wake, shutdown, app, db, suppressions, execute_fault);
                })
                .map_err(|e| format!("Failed to spawn queue worker: {}", e))?;
            workers.push(handle);
        }
        Ok(())
    }

    pub fn max_attempts(&self) -> u32 {
        self.max_attempts.load(Ordering::SeqCst).max(1)
    }

    /// Count jobs currently in `queued` state (memory scheduler)
    pub fn queued_job_count(&self) -> Result<usize, String> {
        Ok(self.status()?.pending)
    }

    /// Arm injected execute failures (per-queue; safe for parallel tests)
    #[cfg(feature = "test-support")]
    pub fn arm_fault(&self) {
        self.execute_fault.store(true, Ordering::SeqCst);
    }

    /// Clear injected execute failures
    #[cfg(feature = "test-support")]
    pub fn clear_fault(&self) {
        self.execute_fault.store(false, Ordering::SeqCst);
    }

    /// Arm injected scheduler-retry failure after a successful DB write
    #[cfg(feature = "test-support")]
    pub fn arm_retry_apply_fault(&self) {
        self.retry_apply_fault.store(true, Ordering::SeqCst);
    }

    /// Shared PathSuppression used by Watcher moves and phash near-dedup orphans.
    pub fn path_suppressions(&self) -> Result<Arc<PathSuppression>, String> {
        self.suppressions
            .lock()
            .map(|g| Arc::clone(&*g))
            .map_err(|e| format!("queue suppressions lock: {}", e))
    }

    /// No new job starts until the returned guard is dropped; None when already paused
    pub fn pause(&self) -> Result<Option<QueuePause<'_>>, String> {
        let mut guard = self.inner.lock().map_err(|e| format!("queue lock: {e}"))?;
        let was_paused = std::mem::replace(&mut guard.scheduler.paused, true);
        drop(guard);
        Ok((!was_paused).then(|| QueuePause(self)))
    }

    pub fn running_job_count(&self) -> Result<usize, String> {
        let guard = self.inner.lock().map_err(|e| format!("queue lock: {e}"))?;
        Ok(guard.scheduler.running.len())
    }

    /// After a restore, while paused: every job in memory belongs to the replaced library,
    /// whose file ids may mean other videos now. The scrape and move jobs saved in the backup
    /// do not start either. Returns how many jobs were waiting.
    pub fn follow_restored_database(
        &self,
        db: &Arc<Mutex<Database>>,
        reason: &str,
    ) -> Result<usize, String> {
        let waiting = {
            let mut guard = self.inner.lock().map_err(|e| format!("queue lock: {e}"))?;
            let waiting = guard.scheduler.cancel_waiting(reason);
            guard.scheduler.jobs.clear();
            waiting
        };
        self.emit_cancelled(&waiting, reason);
        {
            let guard = db.lock().map_err(|e| format!("Database lock error: {e}"))?;
            guard
                .reset_running_jobs_to_queued()
                .and_then(|_| guard.cancel_queued_pipeline_jobs(reason))
                .map_err(|e| format!("cancel restored jobs: {e}"))?;
        }
        self.recover_from_database_inner(db)?;
        Ok(waiting.len())
    }

    fn emit_cancelled(&self, jobs: &[JobRecord], reason: &str) {
        for job in jobs {
            let message = Some(reason.to_string());
            self.emit_queue_event(&job.kind, job.id, job.state, job.attempts, message, false);
        }
    }

    /// What a worker does first
    #[cfg(test)]
    pub fn start_one_for_test(&self) -> Option<u64> {
        Some(self.inner.lock().unwrap().scheduler.dispatch_one()?.id)
    }

    #[cfg(test)]
    pub fn finish_for_test(&self, id: u64) {
        self.inner.lock().unwrap().scheduler.complete_success(id);
    }

    /// Bind the shared DB without starting workers (startup recovery / integration tests).
    pub fn bind_database(&self, db: Arc<Mutex<Database>>) -> Result<(), String> {
        *self
            .db
            .lock()
            .map_err(|e| format!("queue db lock: {}", e))? = Some(Arc::clone(&db));
        self.recover_from_database_once(&db)
    }

    /// After recovery, start workers when any jobs remain queued.
    ///
    /// Suppressions lookup failures are logged and treated as a soft skip
    /// (same as the former inline setup branch). `bind_and_start` errors
    /// propagate to the caller for ErrorLog handling.
    pub fn resume_if_pending(
        &self,
        app: AppHandle,
        db: Arc<Mutex<Database>>,
    ) -> Result<(), String> {
        if self.queued_job_count().unwrap_or(0) == 0 {
            return Ok(());
        }
        match self.path_suppressions() {
            Ok(suppressions) => self.bind_and_start(app, db, suppressions),
            Err(e) => {
                eprintln!("warn: task queue suppressions for resume: {e}");
                if let Ok(guard) = db.lock() {
                    if let Err(log_err) = guard.insert_error_log(
                        error_log_category_queue,
                        None,
                        None,
                        &format!("task queue suppressions for resume: {e}"),
                        None,
                    ) {
                        eprintln!("warn: ErrorLog after suppressions failure: {log_err}");
                    }
                }
                Ok(())
            }
        }
    }

    /// Bind runtime deps and ensure worker threads are running.
    /// `suppressions` should be the same Arc the Watcher uses so moves stay suppressed.
    /// Re-binding updates the shared suppressions pointer used by existing workers.
    /// Recovery runs once after DB bind and **before** workers start.
    pub fn bind_and_start(
        &self,
        app: AppHandle,
        db: Arc<Mutex<Database>>,
        suppressions: Arc<PathSuppression>,
    ) -> Result<(), String> {
        {
            *self
                .app
                .lock()
                .map_err(|e| format!("queue app lock: {}", e))? = Some(app.clone());
            *self
                .db
                .lock()
                .map_err(|e| format!("queue db lock: {}", e))? = Some(Arc::clone(&db));
            *self
                .suppressions
                .lock()
                .map_err(|e| format!("queue suppressions lock: {}", e))? =
                Arc::clone(&suppressions);
        }
        self.recover_from_database_once(&db)?;
        self.ensure_workers(app, db)
    }

    /// Reset `running`→`queued`, load durable jobs into the in-memory scheduler once.
    fn recover_from_database_once(&self, db: &Arc<Mutex<Database>>) -> Result<(), String> {
        if self.recovered.load(Ordering::SeqCst) {
            return Ok(());
        }

        let result = self.recover_from_database_inner(db);
        match &result {
            Ok(()) => {
                self.recovered.store(true, Ordering::SeqCst);
            }
            Err(e) => {
                if let Ok(guard) = db.lock() {
                    if let Err(log_err) = guard.insert_error_log(
                        error_log_category_queue,
                        None,
                        None,
                        &format!("task queue recovery failed: {e}"),
                        None,
                    ) {
                        eprintln!("task_queue: ErrorLog after recovery failure: {log_err}");
                    }
                } else {
                    eprintln!("task_queue: recovery failed (db lock): {e}");
                }
            }
        }
        result
    }

    fn recover_from_database_inner(&self, db: &Arc<Mutex<Database>>) -> Result<(), String> {
        let rows = {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            let reset = guard
                .reset_running_jobs_to_queued()
                .map_err(|e| format!("reset running jobs: {}", e))?;
            if reset > 0 {
                eprintln!("task_queue: reset {reset} running job(s) to queued");
            }
            let _ = guard.prune_terminal_jobs(max_terminal_jobs);
            guard
                .list_jobs_with_status(&[
                    "queued",
                    "running",
                    "succeeded",
                    "failed",
                    "cancelled",
                ])
                .map_err(|e| format!("list jobs: {}", e))?
        };

        let mut loaded = Vec::new();
        for row in rows {
            match Self::job_record_from_row(&row) {
                Ok(record) => loaded.push(record),
                Err(err_msg) => {
                    let detail = format!(
                        "type={} payload={}",
                        row.job_type,
                        row.payload.chars().take(200).collect::<String>()
                    );
                    {
                        let guard = db
                            .lock()
                            .map_err(|e| format!("Database lock error: {}", e))?;
                        if let Err(e) = guard.mark_job_failed(
                            row.id,
                            row.attempts,
                            &err_msg,
                            false,
                        ) {
                            eprintln!(
                                "task_queue: mark_job_failed for bad payload id={}: {e}",
                                row.id
                            );
                            return Err(format!(
                                "mark_job_failed for job {}: {e}",
                                row.id
                            ));
                        }
                        if let Err(e) = guard.insert_error_log(
                            error_log_category_queue,
                            None,
                            None,
                            &format!("job {} load failed: {err_msg}", row.id),
                            Some(&detail),
                        ) {
                            eprintln!("task_queue: ErrorLog after bad job payload: {e}");
                        }
                    }
                    loaded.push(JobRecord {
                        id: row.id as u64,
                        kind: JobKind::Pipeline {
                            file_id: 0,
                            options: PipelineOptions {
                                enable_scrape: false,
                                enable_move: false,
                                enable_preview: false,
                            },
                        },
                        state: JobState::Failed,
                        error: Some(err_msg),
                        retryable: false,
                        attempts: row.attempts,
                        max_attempts: row.max_attempts.max(1),
                        stop_flag: None,
                        failed_scrape: None,
                        stopped_by_reset: Arc::default(),
                    });
                }
            }
        }

        // Nobody retries a video that has left the library
        let failed = |job: &JobRecord| {
            job.waits_for_retry() && matches!(job.kind, JobKind::Pipeline { .. })
        };
        let files: Vec<i64> =
            loaded.iter().filter(|job| failed(job)).map(|job| job.kind.file_id()).collect();
        {
            let guard = db
                .lock()
                .map_err(|e| format!("Database lock error: {}", e))?;
            let known = guard
                .get_file_paths_by_ids(&files)
                .map_err(|e| format!("look up files of failed jobs: {e}"))?;
            let gone = |job: &JobRecord| failed(job) && !known.contains_key(&job.kind.file_id());
            let ids: Vec<i64> =
                loaded.iter().filter(|job| gone(job)).map(|job| job.id as i64).collect();
            for ids in ids.chunks(500) {
                guard.delete_jobs_by_ids(ids).map_err(|e| format!("delete failed jobs: {e}"))?;
            }
            loaded.retain(|job| !gone(job));
        }

        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?;
            for record in loaded {
                inner.scheduler.ingest_record(record);
            }
            let _ = inner.scheduler.prune_terminal_history();
        }

        // Align DB prune with in-memory prune after load
        if let Ok(guard) = db.lock() {
            let _ = guard.prune_terminal_jobs(max_terminal_jobs);
        }
        Ok(())
    }

    fn job_record_from_row(row: &crate::database::JobRow) -> Result<JobRecord, String> {
        let state = parse_job_state(&row.status)?;
        // After reset, running should not appear; treat stray running as queued
        let state = if state == JobState::Running {
            JobState::Queued
        } else {
            state
        };
        let kind = JobKind::from_db(&row.job_type, &row.payload)?;
        Ok(JobRecord {
            id: row.id as u64,
            kind,
            state,
            error: row.error.clone(),
            retryable: row.retryable,
            attempts: row.attempts,
            max_attempts: row.max_attempts.max(1),
            stop_flag: None,
            failed_scrape: None,
            stopped_by_reset: Arc::default(),
        })
    }

    fn with_db<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Database) -> Result<T, String>,
    {
        let slot = self
            .db
            .lock()
            .map_err(|e| format!("queue db lock: {}", e))?;
        let db = slot
            .as_ref()
            .ok_or_else(|| "task queue database not bound".to_string())?;
        let guard = db
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        f(&guard)
    }

    #[cfg(feature = "test-support")]
    fn delete_pruned_jobs(&self, pruned: &[u64]) -> Result<(), String> {
        let db = {
            let slot = self
                .db
                .lock()
                .map_err(|e| format!("queue db lock: {}", e))?;
            slot.as_ref()
                .ok_or_else(|| "task queue database not bound".to_string())?
                .clone()
        };
        delete_pruned_job_ids(&db, pruned)
    }

    fn ensure_workers(
        &self,
        app: AppHandle,
        db: Arc<Mutex<Database>>,
    ) -> Result<(), String> {
        let mut workers = self
            .workers
            .lock()
            .map_err(|e| format!("queue workers lock: {}", e))?;
        if !workers.is_empty() {
            return Ok(());
        }

        self.shutdown.store(false, Ordering::SeqCst);
        let concurrency = {
            let guard = self
                .inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?;
            guard.scheduler.concurrency()
        };

        for i in 0..concurrency {
            let inner = Arc::clone(&self.inner);
            let wake = Arc::clone(&self.wake);
            let shutdown = Arc::clone(&self.shutdown);
            let app = app.clone();
            let db = Arc::clone(&db);
            let suppressions = Arc::clone(&self.suppressions);
            let execute_fault = Arc::clone(&self.execute_fault);
            let handle = thread::Builder::new()
                .name(format!("dam-task-queue-{}", i))
                .spawn(move || {
                    worker_loop(inner, wake, shutdown, app, db, suppressions, execute_fault);
                })
                .map_err(|e| format!("Failed to spawn queue worker: {}", e))?;
            workers.push(handle);
        }
        Ok(())
    }

    /// Enqueue a job; returns job id. Persists then emits. Wakes a worker.
    pub fn enqueue(
        &self,
        kind: JobKind,
        stop_flag: Option<Arc<AtomicBool>>,
    ) -> Result<u64, String> {
        let max_attempts = self.max_attempts();
        let payload = kind.to_payload_json()?;
        // The new job takes their place, or they would pile up
        let replaced = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?
            .scheduler
            .replaced_by(&kind);
        let replaced_rows: Vec<i64> = replaced.iter().map(|id| *id as i64).collect();
        let id = self.with_db(|db| {
            let insert = || {
                let tx = db.immediate_tx()?;
                let id = db.insert_job(&crate::database::NewJobRow {
                    status: JobState::Queued.as_str(),
                    job_type: kind.label(),
                    payload: &payload,
                    attempts: 0,
                    max_attempts,
                    error: None,
                    retryable: true,
                })?;
                db.delete_jobs_by_ids(&replaced_rows)?;
                tx.commit()?;
                Ok(id as u64)
            };
            insert().map_err(|e: rusqlite::Error| format!("insert job: {}", e))
        })?;

        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?;
            let record = JobRecord {
                id,
                kind: kind.clone(),
                state: JobState::Queued,
                error: None,
                retryable: true,
                attempts: 0,
                max_attempts,
                stop_flag,
                failed_scrape: None,
                stopped_by_reset: Arc::default(),
            };
            guard.scheduler.ingest_instead_of(record, &replaced);
        }
        self.emit_queue_event(&kind, id, JobState::Queued, 0, None, true);
        self.wake_workers();
        Ok(id)
    }

    pub fn enqueue_pipeline(
        &self,
        file_id: i64,
        options: PipelineOptions,
        stop_flag: Option<Arc<AtomicBool>>,
    ) -> Result<u64, String> {
        self.enqueue(JobKind::Pipeline { file_id, options }, stop_flag)
    }

    /// Skip enqueue when the same file already has a Queued/Running pipeline job
    pub fn has_active_pipeline(&self, file_id: i64) -> Result<bool, String> {
        let guard = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?;
        Ok(guard.scheduler.has_active_pipeline(file_id))
    }

    pub fn has_active_job(&self, file_id: i64) -> Result<bool, String> {
        let guard = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?;
        Ok(guard.scheduler.has_active_job(file_id))
    }

    /// See [`Scheduler::steps_left`]
    pub fn steps_left(
        &self,
        file_id: i64,
        wanted: &PipelineOptions,
    ) -> Result<PipelineOptions, String> {
        let guard = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?;
        Ok(guard.scheduler.steps_left(file_id, wanted))
    }

    pub fn enqueue_phash(
        &self,
        job: PhashJob,
        stop_flag: Option<Arc<AtomicBool>>,
    ) -> Result<u64, String> {
        self.enqueue(
            JobKind::Phash {
                file_id: job.file_id,
                path: job.path,
            },
            stop_flag,
        )
    }

    /// Apply in-memory scheduler retry (optional test fault runs first).
    fn apply_scheduler_retry(&self, job_id: u64) -> Result<JobRecord, String> {
        #[cfg(feature = "test-support")]
        if self.retry_apply_fault.swap(false, Ordering::SeqCst) {
            return Err("injected scheduler retry failure".to_string());
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?;
        guard
            .scheduler
            .retry(job_id)
            .map(|job| (*job).clone())
    }

    /// Jobs are changed in memory and in the library, so no backup may be restored in between
    pub(crate) fn hold_library(&self) -> Result<Option<moving::Claim>, String> {
        let db = self.db.lock().map_err(|e| format!("queue db lock: {}", e))?.clone();
        db.map(|db| moving::try_claim(&db, Work::Scan))
            .transpose()
            .map_err(|_| "正在還原備份，請等它完成後再試一次".to_string())
    }

    pub fn retry(&self, job_id: u64) -> Result<u64, String> {
        let _holding = self.hold_library()?;
        // Validate and snapshot failed fields for possible DB rollback
        let previous = {
            let guard = self
                .inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?;
            let job = guard
                .scheduler
                .get(job_id)
                .ok_or_else(|| format!("Unknown job id {}", job_id))?;
            if job.state != JobState::Failed {
                return Err(format!(
                    "Job {} is {:?} (only Failed can retry)",
                    job_id,
                    job.state.as_str()
                ));
            }
            if !job.retryable {
                return Err(format!("Job {} is not retryable", job_id));
            }
            (job.attempts, job.error.clone(), job.retryable)
        };

        // Persist queued + reset attempts before touching in-memory scheduler
        self.with_db(|db| {
            db.update_job_state(
                job_id as i64,
                JobState::Queued.as_str(),
                0,
                None,
                true,
            )
            .map_err(|e| format!("persist retry for job {}: {}", job_id, e))
        })?;

        let apply_result = self.apply_scheduler_retry(job_id);

        let job = match apply_result {
            Ok(job) => job,
            Err(e) => {
                if let Err(rb) = self.with_db(|db| {
                    db.update_job_state(
                        job_id as i64,
                        JobState::Failed.as_str(),
                        previous.0,
                        previous.1.as_deref(),
                        previous.2,
                    )
                    .map_err(|rb| format!("rollback retry for job {}: {}", job_id, rb))
                }) {
                    eprintln!(
                        "warn: retry scheduler failed for job {job_id}: {e}; DB rollback also failed: {rb}"
                    );
                } else {
                    eprintln!(
                        "warn: retry scheduler failed for job {job_id}: {e}; rolled DB row back to failed"
                    );
                }
                return Err(e);
            }
        };
        self.emit_queue_event(
            &job.kind,
            job_id,
            JobState::Queued,
            job.attempts,
            Some("retry queued".to_string()),
            true,
        );
        self.wake_workers();
        Ok(job_id)
    }

    /// Call before the settings are reset, while nobody can read them. The user retries the
    /// stopped jobs once the settings are back
    pub fn stop_moves_before_reset(&self) -> Result<StoppedMoves, String> {
        let (stopped, mut jobs) = {
            let mut guard = self.inner.lock().map_err(|e| format!("queue lock: {}", e))?;
            let stopped = guard.scheduler.stop_moves();
            let jobs = guard.scheduler.records(stopped.running.iter().chain(&stopped.queued));
            (stopped, jobs)
        };
        // A running job writes its own end; until then a restart must not queue it again
        for job in &mut jobs {
            job.state = JobState::Failed;
            job.error = Some(stopped_by_reset.to_string());
            job.retryable = true;
        }
        if let Err(e) = self.persist_together(&jobs) {
            // The rows are as before
            self.inner
                .lock()
                .map_err(|e| format!("queue lock: {}", e))?
                .scheduler
                .undo_stop(&stopped);
            return Err(format!("stop waiting jobs: {e}"));
        }
        self.tell_changed(&jobs);
        Ok(stopped)
    }

    /// The reset did not happen after all, so the jobs go on waiting for the settings
    pub fn undo_stop(&self, stopped: &StoppedMoves) -> Result<(), String> {
        let jobs = {
            let mut guard = self.inner.lock().map_err(|e| format!("queue lock: {}", e))?;
            guard.scheduler.undo_stop(stopped);
            guard.scheduler.records(stopped.running.iter().chain(&stopped.queued))
        };
        self.persist_together(&jobs)?;
        self.tell_changed(&jobs);
        self.wake_workers();
        Ok(())
    }

    fn persist_together(&self, jobs: &[JobRecord]) -> Result<(), String> {
        self.with_db(|db| {
            let persist = || {
                let tx = db.immediate_tx()?;
                for job in jobs {
                    let (id, state, error) = (job.id as i64, job.state.as_str(), &job.error);
                    db.update_job_state(id, state, job.attempts, error.as_deref(), job.retryable)?;
                }
                tx.commit()
            };
            persist().map_err(|e: rusqlite::Error| e.to_string())
        })
    }

    /// One event is enough: the page asks for the whole status
    fn tell_changed(&self, jobs: &[JobRecord]) {
        if let Some(job) = jobs.last() {
            let message = job.error.clone();
            self.emit_queue_event(&job.kind, job.id, job.state, job.attempts, message, true);
        }
    }

    pub fn status(&self) -> Result<TaskQueueStatus, String> {
        let guard = self
            .inner
            .lock()
            .map_err(|e| format!("queue lock: {}", e))?;
        Ok(guard.scheduler.status_snapshot())
    }

    fn wake_workers(&self) {
        let (lock, cvar) = &*self.wake;
        if let Ok(guard) = lock.lock() {
            cvar.notify_all();
            drop(guard);
        }
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.wake_workers();
        if let Ok(mut workers) = self.workers.lock() {
            for handle in workers.drain(..) {
                let _ = handle.join();
            }
        }
    }

    fn emit_queue_event(
        &self,
        kind: &JobKind,
        job_id: u64,
        state: JobState,
        attempt: u32,
        message: Option<String>,
        retryable: bool,
    ) {
        let payload = TaskQueueProgressEvent {
            job_id,
            file_id: kind.file_id(),
            kind: kind.label().to_string(),
            state: state.as_str().to_string(),
            attempt,
            message,
            retryable,
        };
        if let Ok(guard) = self.app.lock() {
            if let Some(app) = guard.as_ref() {
                let _ = app.emit(queue_event_name, payload);
            }
        }
    }
}

pub struct QueuePause<'a>(&'a TaskQueue);

impl Drop for QueuePause<'_> {
    fn drop(&mut self) {
        let mut guard = self.0.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.scheduler.paused = false;
        drop(guard);
        self.0.wake_workers();
    }
}

impl Default for TaskQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TaskQueue {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Apply an execute outcome to the scheduler (shared by workers and test drain).
fn apply_exec_outcome(
    scheduler: &mut Scheduler,
    job: &JobRecord,
    outcome: ExecOutcome,
) -> (Option<JobRecord>, Vec<u64>, bool) {
    match outcome {
        ExecOutcome::Success => match scheduler.complete_success(job.id) {
            Some((rec, pruned)) => (Some(rec), pruned, false),
            None => (None, Vec::new(), false),
        },
        ExecOutcome::LeftToUser { error } => match scheduler.complete_failed(job.id, error, true)
        {
            Some((rec, pruned)) => (Some(rec), pruned, false),
            None => (None, Vec::new(), false),
        },
        ExecOutcome::NotReady { .. } if job.was_stopped() => {
            let error = stopped_by_reset.to_string();
            match scheduler.complete_failed(job.id, error, true) {
                Some((rec, pruned)) => (Some(rec), pruned, false),
                None => (None, Vec::new(), false),
            }
        }
        ExecOutcome::NotReady { reason } => {
            (scheduler.put_back(job.id, reason), Vec::new(), false)
        }
        ExecOutcome::Failed {
            error,
            retryable,
            failed_scrape,
        } => {
            if let Some(job) = scheduler.jobs.get_mut(&job.id) {
                job.failed_scrape = failed_scrape;
            }
            if retryable && job.attempts < job.max_attempts {
                (
                    scheduler.requeue_after_failure(job.id, error),
                    Vec::new(),
                    false,
                )
            } else {
                match scheduler.complete_failed(job.id, error, retryable) {
                    Some((rec, pruned)) => (Some(rec), pruned, true),
                    None => (None, Vec::new(), false),
                }
            }
        }
        ExecOutcome::Cancelled { message } => match scheduler.complete_cancelled(job.id, message)
        {
            Some((rec, pruned)) => (Some(rec), pruned, false),
            None => (None, Vec::new(), false),
        },
    }
}

fn write_exhaustion_error_log(db: &Database, rec: &JobRecord) {
    let msg = format!(
        "job {} exhausted retries ({}/{}): {}",
        rec.id,
        rec.attempts,
        rec.max_attempts,
        rec.error.as_deref().unwrap_or("unknown")
    );
    if let Err(e) = db.insert_error_log(
        error_log_category_queue,
        Some(rec.kind.file_id()),
        None,
        &msg,
        Some(rec.kind.label()),
    ) {
        eprintln!("task_queue: ErrorLog on retry exhaustion: {e}");
    }
}

fn worker_loop(
    inner: Arc<Mutex<QueueInner>>,
    wake: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    app: AppHandle,
    db: Arc<Mutex<Database>>,
    suppressions: Arc<Mutex<Arc<PathSuppression>>>,
    execute_fault: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::SeqCst) {
        // Claim exactly one job — never mark more Running than this worker will run
        let job = {
            let mut guard = match inner.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            guard.scheduler.dispatch_one()
        };

        let Some(job) = job else {
            let (lock, cvar) = &*wake;
            let Ok(guard) = lock.lock() else {
                break;
            };
            let _ = cvar.wait_timeout(guard, Duration::from_millis(200)).ok();
            continue;
        };

        if let Err(e) = persist_job_state(&db, &job) {
            eprintln!("task_queue: persist running failed for {}: {}", job.id, e);
        }
        emit_progress(&app, &job, JobState::Running, None, job.retryable);

        let supp = suppressions
            .lock()
            .ok()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|| Arc::new(PathSuppression::default()));
        let outcome = execute_job(
            &job,
            Some(&app),
            &|| pipeline::load_settings(&app),
            &db,
            supp.as_ref(),
            execute_fault.as_ref(),
        );
        let not_ready = matches!(outcome, ExecOutcome::NotReady { .. });
        if let ExecOutcome::NotReady { reason } = &outcome {
            crate::commands::persist_settings_warning(&db, reason);
        }

        // A restore waits until the end is written down as well
        let _ending = moving::try_claim(&db, Work::File(job.kind.file_id()));
        let (finished, pruned, write_exhaustion_log) = {
            let mut guard = match inner.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            apply_exec_outcome(&mut guard.scheduler, &job, outcome)
        };

        if let Some(ref rec) = finished {
            if let Err(e) = persist_job_state(&db, rec) {
                eprintln!("task_queue: persist finish failed for {}: {}", rec.id, e);
            }
            if write_exhaustion_log {
                if let Ok(guard) = db.lock() {
                    write_exhaustion_error_log(&guard, rec);
                }
            }
            if let Err(e) = delete_pruned_job_ids(&db, &pruned) {
                eprintln!("task_queue: prune delete failed: {e}");
            }
            let message = if rec.state == JobState::Queued && !not_ready {
                Some("auto-retry queued".to_string())
            } else {
                rec.error.clone()
            };
            emit_progress(&app, rec, rec.state, message, rec.retryable);
        }

        wake.1.notify_all();
    }
}

fn persist_job_state(db: &Arc<Mutex<Database>>, job: &JobRecord) -> Result<(), String> {
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .update_job_state(
            job.id as i64,
            job.state.as_str(),
            job.attempts,
            job.error.as_deref(),
            job.retryable,
        )
        .map_err(|e| format!("update job {}: {}", job.id, e))
}

fn delete_pruned_job_ids(db: &Arc<Mutex<Database>>, pruned: &[u64]) -> Result<(), String> {
    if pruned.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = pruned.iter().map(|id| *id as i64).collect();
    let guard = db
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    guard
        .delete_jobs_by_ids(&ids)
        .map_err(|e| format!("delete pruned jobs: {}", e))?;
    let _ = guard.prune_terminal_jobs(max_terminal_jobs);
    Ok(())
}

enum ExecOutcome {
    Success,
    Failed {
        error: String,
        retryable: bool,
        /// Set when the sources had nothing either
        failed_scrape: Option<String>,
    },
    /// Everything else is done. Only the user asks the sources again, with a manual retry:
    /// a moment later they would say the same, or be asked too often. Already logged.
    /// The same goes for a job that was stopped by a reset of the settings
    LeftToUser { error: String },
    /// Not the fault of the job: it stays queued
    NotReady { reason: String },
    Cancelled { message: Option<String> },
}

impl ExecOutcome {
    fn failed(error: String) -> Self {
        Self::Failed {
            error,
            retryable: true,
            failed_scrape: None,
        }
    }
}

fn execute_job(
    job: &JobRecord,
    app: Option<&AppHandle>,
    load_settings: &dyn Fn() -> anyhow::Result<AppSettings>,
    db: &Arc<Mutex<Database>>,
    suppressions: &PathSuppression,
    execute_fault: &AtomicBool,
) -> ExecOutcome {
    if job
        .stop_flag
        .as_ref()
        .map(|f| f.load(Ordering::SeqCst))
        .unwrap_or(false)
    {
        return ExecOutcome::Cancelled {
            message: Some("stopped before start".to_string()),
        };
    }

    if execute_fault.load(Ordering::SeqCst) {
        return ExecOutcome::failed("injected execute fault".to_string());
    }

    match &job.kind {
        JobKind::Pipeline { file_id, options } => {
            // Soft-skip before requiring AppHandle: exact-dedup may have deleted the
            // row, or near-phash flagged suspected_duplicate, while this job was queued.
            // Must be Success (not Failed+retry) so the queue does not thrash.
            if let Ok(guard) = db.lock() {
                match guard.get_file_by_id(*file_id) {
                    Err(_) => {
                        eprintln!(
                            "task_queue: soft-skip pipeline file_id {} (row gone; exact dedup)",
                            file_id
                        );
                        return ExecOutcome::Success;
                    }
                    Ok(file) if crate::file_status::blocks_auto_pipeline(&file.status) => {
                        eprintln!(
                            "task_queue: soft-skip pipeline file_id {} status={}",
                            file_id, file.status
                        );
                        return ExecOutcome::Success;
                    }
                    Ok(_) => {}
                }
            }

            let settings = match load_settings() {
                Ok(settings) => settings,
                Err(e) => {
                    return ExecOutcome::NotReady {
                        reason: format!("{e:#}"),
                    }
                }
            };
            // Reset while this job waited for them: these are the defaults
            if job.was_stopped() {
                return ExecOutcome::LeftToUser { error: stopped_by_reset.to_string() };
            }
            // Re-soften from DB on every run (including retry) so already-moved /
            // already-previewed rows do not re-run the full chain
            let mut effective = pipeline::options_without_lock(
                db,
                *file_id,
                options,
                &settings,
                true,
                &mut crate::studio_fold::StudioNames::default(),
            )
            .unwrap_or_else(|_| options.clone());
            let earlier_scrape = job.failed_scrape.clone().filter(|_| effective.enable_scrape);
            if earlier_scrape.is_some() {
                effective.enable_scrape = false;
            }
            if effective.is_noop() {
                return match earlier_scrape {
                    Some(error) => ExecOutcome::LeftToUser { error },
                    None => ExecOutcome::Success,
                };
            }

            let Some(app) = app else {
                return ExecOutcome::failed("app handle required for non-noop pipeline".to_string());
            };

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pipeline::run_for_file(
                    app,
                    db,
                    *file_id,
                    &effective,
                    &settings,
                    job.stop_flag.as_deref(),
                    Some(suppressions),
                )
            }));
            match result {
                Ok(r) => {
                    if r.aborted {
                        ExecOutcome::Cancelled {
                            message: Some("aborted by stop_flag".to_string()),
                        }
                    } else {
                        let choice_waits = db.lock().is_ok_and(|guard| {
                            guard.has_scrape_choice_pending(*file_id).unwrap_or(false)
                        });
                        outcome_of(r, earlier_scrape, choice_waits)
                    }
                }
                Err(payload) => ExecOutcome::failed(format!("pipeline panic: {:?}", payload)),
            }
        }
        JobKind::Phash { file_id, path } => {
            if job
                .stop_flag
                .as_ref()
                .map(|f| f.load(Ordering::SeqCst))
                .unwrap_or(false)
            {
                return ExecOutcome::Cancelled {
                    message: Some("stopped before phash".to_string()),
                };
            }
            let phash_job = PhashJob {
                file_id: *file_id,
                path: path.clone(),
            };
            let results = scanner::compute_phash_jobs(vec![phash_job]);
            let max_distance =
                load_settings().unwrap_or_default().effective_near_phash_max_distance();
            match db.lock() {
                Ok(guard) => match scanner::write_phashes(
                    &guard,
                    &results,
                    Some(suppressions),
                    max_distance,
                ) {
                    Ok(outcomes) => {
                        let skipped = outcomes.iter().any(|(_, o)| {
                            matches!(
                                o,
                                scanner::PhashApplyOutcome::SkippedDuplicate { .. }
                                    | scanner::PhashApplyOutcome::Tombstoned { .. }
                            )
                        });
                        if skipped {
                            eprintln!(
                                "task_queue: phash job for file {} skipped as exact-duplicate/tombstone (path suppressed)",
                                file_id
                            );
                        }
                        let suspected = outcomes.iter().any(|(_, o)| {
                            matches!(o, scanner::PhashApplyOutcome::SuspectedDuplicate { .. })
                        });
                        if suspected {
                            eprintln!(
                                "task_queue: phash job for file {} marked suspected_duplicate (no auto-handle)",
                                file_id
                            );
                        }
                        ExecOutcome::Success
                    }
                    Err(e) => ExecOutcome::failed(e.to_string()),
                },
                Err(e) => ExecOutcome::failed(format!("db lock: {}", e)),
            }
        }
    }
}

/// `earlier_scrape`: what a former attempt of this job got from the sources.
/// `choice_waits`: they had several matches, which is for the user and not a failure
fn outcome_of(
    result: pipeline::PipelineResult,
    earlier_scrape: Option<String>,
    choice_waits: bool,
) -> ExecOutcome {
    let only_scrape = result.errors.len() == usize::from(result.scrape_error.is_some());
    let failed_scrape = earlier_scrape.clone().or(result.scrape_error.filter(|_| !choice_waits));
    match (only_scrape, failed_scrape) {
        (true, None) => ExecOutcome::Success,
        (true, Some(error)) => ExecOutcome::LeftToUser { error },
        (false, failed_scrape) => ExecOutcome::Failed {
            error: earlier_scrape.into_iter().chain(result.errors).collect::<Vec<_>>().join("; "),
            retryable: true,
            failed_scrape,
        },
    }
}

fn emit_progress(
    app: &AppHandle,
    job: &JobRecord,
    state: JobState,
    message: Option<String>,
    retryable: bool,
) {
    let payload = TaskQueueProgressEvent {
        job_id: job.id,
        file_id: job.kind.file_id(),
        kind: job.kind.label().to_string(),
        state: state.as_str().to_string(),
        attempt: job.attempts,
        message,
        retryable,
    };
    let _ = app.emit(queue_event_name, payload);
}

#[cfg(feature = "test-support")]
impl TaskQueue {
    fn persist_record(&self, job: &JobRecord) -> Result<(), String> {
        self.with_db(|db| {
            db.update_job_state(
                job.id as i64,
                job.state.as_str(),
                job.attempts,
                job.error.as_deref(),
                job.retryable,
            )
            .map_err(|e| format!("persist job {}: {}", job.id, e))
        })
    }

    /// Synchronously claim and finish pending jobs without worker threads (tests).
    pub fn drain_for_test(&self) -> Result<usize, String> {
        let db = {
            let slot = self
                .db
                .lock()
                .map_err(|e| format!("queue db lock: {}", e))?;
            slot.as_ref()
                .ok_or_else(|| "task queue database not bound".to_string())?
                .clone()
        };
        let suppressions = self.path_suppressions()?;
        let mut finished_count = 0usize;
        loop {
            let job = {
                let mut guard = self
                    .inner
                    .lock()
                    .map_err(|e| format!("queue lock: {}", e))?;
                guard.scheduler.dispatch_one()
            };
            let Some(job) = job else {
                break;
            };
            self.persist_record(&job)?;
            let outcome = execute_job(
                &job,
                None,
                &|| Ok(AppSettings::default()),
                &db,
                suppressions.as_ref(),
                self.execute_fault.as_ref(),
            );
            let (finished, pruned, write_exhaustion_log) = {
                let mut guard = self
                    .inner
                    .lock()
                    .map_err(|e| format!("queue lock: {}", e))?;
                apply_exec_outcome(&mut guard.scheduler, &job, outcome)
            };
            if let Some(ref rec) = finished {
                self.persist_record(rec)?;
                if write_exhaustion_log {
                    self.with_db(|db| {
                        write_exhaustion_error_log(db, rec);
                        Ok(())
                    })?;
                }
                self.delete_pruned_jobs(&pruned)?;
                finished_count = finished_count.saturating_add(1);
                // Auto-retry leaves job queued — continue draining
                if rec.state == JobState::Queued {
                    continue;
                }
            }
        }
        Ok(finished_count)
    }

    /// Recover from DB then run any queued jobs (no further caller action needed).
    /// Uses the same pending gate as [`Self::resume_if_pending`].
    pub fn recover_and_resume_for_test(
        &self,
        db: Arc<Mutex<Database>>,
    ) -> Result<usize, String> {
        self.bind_database(db)?;
        // Same gate as resume_if_pending (production starts workers; tests drain)
        if self.queued_job_count()? == 0 {
            return Ok(0);
        }
        self.drain_for_test()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn pipeline_kind(file_id: i64) -> JobKind {
        JobKind::Pipeline {
            file_id,
            options: PipelineOptions {
                enable_scrape: false,
                enable_move: false,
                enable_preview: false,
            },
        }
    }

    #[test]
    fn enqueue_assigns_monotonic_ids() {
        let mut s = Scheduler::new(2);
        let a = s.enqueue(pipeline_kind(1), None, 3);
        let b = s.enqueue(pipeline_kind(2), None, 3);
        assert_eq!(a, 1);
        assert_eq!(b, 2);
    }

    #[test]
    fn has_active_pipeline_detects_queued_and_running() {
        let mut s = Scheduler::new(2);
        assert!(!s.has_active_pipeline(7));
        let id = s.enqueue(pipeline_kind(7), None, 3);
        assert!(s.has_active_pipeline(7));
        assert!(!s.has_active_pipeline(8));
        let job = s.dispatch_one().expect("run");
        assert_eq!(job.id, id);
        assert!(s.has_active_pipeline(7));
        s.complete_success(id);
        assert!(!s.has_active_pipeline(7));
    }

    #[test]
    fn concurrency_limit_caps_dispatch_one() {
        let mut s = Scheduler::new(2);
        s.enqueue(pipeline_kind(10), None, 3);
        s.enqueue(pipeline_kind(20), None, 3);
        s.enqueue(pipeline_kind(30), None, 3);

        let a = s.dispatch_one().expect("first");
        let b = s.dispatch_one().expect("second");
        assert_eq!(s.running_len(), 2);
        assert_eq!(s.pending_len(), 1);
        assert!(s.dispatch_one().is_none());

        s.complete_success(a.id);
        let next = s.dispatch_one().expect("third");
        assert_eq!(next.kind.file_id(), 30);
        let _ = b;
    }

    #[test]
    fn dispatch_one_marks_only_the_claimed_job_running() {
        // Regression: old dispatch_ready marked concurrency jobs Running while a
        // worker only executed one — orphans stayed Running forever.
        let mut s = Scheduler::new(2);
        let a = s.enqueue(pipeline_kind(1), None, 3);
        let b = s.enqueue(pipeline_kind(2), None, 3);
        let c = s.enqueue(pipeline_kind(3), None, 3);

        let taken = s.dispatch_one().expect("claim one");
        assert_eq!(taken.id, a);
        assert_eq!(s.running_len(), 1);
        assert_eq!(s.get(b).unwrap().state, JobState::Queued);
        assert_eq!(s.get(c).unwrap().state, JobState::Queued);

        let taken2 = s.dispatch_one().expect("second worker");
        assert_eq!(taken2.id, b);
        assert_eq!(s.running_len(), 2);
        assert_eq!(s.get(c).unwrap().state, JobState::Queued);
    }

    #[test]
    fn same_file_blocked_job_stays_queued_not_running() {
        let mut s = Scheduler::new(4);
        let j1 = s.enqueue(
            JobKind::Phash {
                file_id: 7,
                path: PathBuf::from("/tmp/a.mp4"),
            },
            None,
            3,
        );
        let j2 = s.enqueue(pipeline_kind(7), None, 3);
        let j3 = s.enqueue(pipeline_kind(8), None, 3);

        let t1 = s.dispatch_one().expect("phash 7");
        let t2 = s.dispatch_one().expect("pipeline 8");
        assert_eq!(t1.id, j1);
        assert_eq!(t2.id, j3);
        // Sibling for file 7 must remain Queued (not orphan Running holding the lock)
        assert_eq!(s.get(j2).unwrap().state, JobState::Queued);
        assert_eq!(s.pending_len(), 1);
        assert_eq!(s.running_len(), 2);

        s.complete_success(j1);
        let t3 = s.dispatch_one().expect("pipeline 7 after unlock");
        assert_eq!(t3.id, j2);
        assert_eq!(t3.kind.file_id(), 7);
    }

    #[test]
    fn failed_jobs_are_marked_and_retryable() {
        let mut s = Scheduler::new(1);
        let id = s.enqueue(pipeline_kind(1), None, 3);
        let started = s.dispatch_one().expect("run");
        assert_eq!(started.id, id);
        assert_eq!(started.attempts, 1);

        s.complete_failed(id, "scrape boom".to_string(), true);
        let job = s.get(id).unwrap();
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.error.as_deref(), Some("scrape boom"));
        assert!(job.retryable);
        assert!(s.failed_ids().contains(&id));

        s.retry(id).expect("retry");
        assert_eq!(s.get(id).unwrap().state, JobState::Queued);
        assert_eq!(s.get(id).unwrap().attempts, 0);
        assert_eq!(s.pending_len(), 1);

        let again = s.dispatch_one().expect("retry run");
        assert_eq!(again.attempts, 1);
    }

    #[test]
    fn manual_retry_resets_attempts_after_exhaustion() {
        let mut s = Scheduler::new(1);
        let id = s.enqueue(pipeline_kind(1), None, 1);
        let _ = s.dispatch_one();
        s.complete_failed(id, "once".to_string(), true);
        // Auto-budget exhausted (1/1) but manual retry still works and resets attempts
        s.retry(id).expect("manual retry after exhaustion");
        assert_eq!(s.get(id).unwrap().state, JobState::Queued);
        assert_eq!(s.get(id).unwrap().attempts, 0);

        let id2 = s.enqueue(pipeline_kind(2), None, 3);
        let _ = s.dispatch_one();
        s.complete_failed(id2, "fatal".to_string(), false);
        let err = s.retry(id2).unwrap_err();
        assert!(err.contains("not retryable"), "{}", err);
    }

    #[test]
    fn cancelled_jobs_are_not_failed() {
        let mut s = Scheduler::new(1);
        let id = s.enqueue(pipeline_kind(1), None, 3);
        let _ = s.dispatch_one();
        s.complete_cancelled(id, Some("stop".into()));
        assert_eq!(s.get(id).unwrap().state, JobState::Cancelled);
        assert!(s.failed_ids().is_empty());
        assert!(s.retry(id).is_err());
    }

    #[test]
    fn status_snapshot_counts() {
        let mut s = Scheduler::new(2);
        let a = s.enqueue(pipeline_kind(1), None, 3);
        let b = s.enqueue(pipeline_kind(2), None, 3);
        let _ = s.dispatch_one();
        let _ = s.dispatch_one();
        s.complete_failed(a, "x".into(), true);
        s.complete_success(b);
        let snap = s.status_snapshot();
        assert_eq!(snap.concurrency, 2);
        assert_eq!(snap.failed, 1);
        assert_eq!(snap.succeeded, 1);
        assert_eq!(snap.running, 0);
        assert_eq!(snap.jobs.len(), 2);
    }

    #[test]
    fn terminal_history_is_pruned_to_bound() {
        let mut s = Scheduler::new(1);
        for i in 0..(max_terminal_jobs as i64 + 25) {
            let id = s.enqueue(pipeline_kind(i + 1), None, 3);
            let _ = s.dispatch_one();
            s.complete_success(id);
        }
        let terminal = s
            .jobs
            .values()
            .filter(|j| j.state == JobState::Succeeded)
            .count();
        assert_eq!(terminal, max_terminal_jobs);
        // Oldest ids pruned
        assert!(s.get(1).is_none());
        assert!(s.get(25).is_none());
        assert!(s.get(26).is_some());
    }

    /// Integration-style: concurrency≥2 workers each claim via dispatch_one
    /// (mirrors worker_loop). Proves no job stuck Running and same-file lock
    /// is released so siblings eventually run.
    #[test]
    fn concurrent_workers_never_orphan_running_or_hold_file_lock() {
        let sched = Arc::new(Mutex::new(Scheduler::new(2)));
        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();

        {
            let mut s = sched.lock().unwrap();
            for i in 0..8 {
                s.enqueue(pipeline_kind(200 + i), None, 3);
            }
            // Same-file pair: second must wait for first (serial), not stick Running
            s.enqueue(
                JobKind::Phash {
                    file_id: 999,
                    path: PathBuf::from("/tmp/x.mp4"),
                },
                None,
                3,
            );
            s.enqueue(pipeline_kind(999), None, 3);
        }

        for _ in 0..2 {
            let sched = Arc::clone(&sched);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                loop {
                    let job = {
                        let mut s = sched.lock().unwrap();
                        // Invariant while claiming: every Running job is owned
                        // by some worker that will complete it (dispatch_one only)
                        let running_before = s.running_len();
                        assert!(running_before <= 2);
                        s.dispatch_one()
                    };
                    let Some(job) = job else {
                        // Drain check: if pending remains but we got None, either
                        // at concurrency or same-file blocked — wait briefly
                        let (pending, running) = {
                            let s = sched.lock().unwrap();
                            (s.pending_len(), s.running_len())
                        };
                        if pending == 0 && running == 0 {
                            break;
                        }
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    thread::sleep(Duration::from_millis(3));
                    let mut s = sched.lock().unwrap();
                    s.complete_success(job.id);
                }
            }));
        }

        barrier.wait();
        for h in handles {
            h.join().unwrap();
        }

        let s = sched.lock().unwrap();
        assert_eq!(s.running_len(), 0, "no orphan Running jobs");
        assert_eq!(
            s.pending_len(),
            0,
            "all work drained including same-file sibling"
        );
        for job in s.jobs.values() {
            assert_ne!(
                job.state,
                JobState::Running,
                "job {} stuck Running",
                job.id
            );
            assert!(
                matches!(job.state, JobState::Succeeded),
                "job {} unexpected {:?}",
                job.id,
                job.state
            );
        }
        // Both jobs for file 999 completed (lock was released)
        let file_999: Vec<_> = s
            .jobs
            .values()
            .filter(|j| j.kind.file_id() == 999)
            .collect();
        assert_eq!(file_999.len(), 2);
    }

    #[test]
    fn concurrent_dispatch_never_exceeds_limit() {
        let sched = Arc::new(Mutex::new(Scheduler::new(2)));
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();

        {
            let mut s = sched.lock().unwrap();
            for i in 0..20 {
                s.enqueue(pipeline_kind(100 + i), None, 3);
            }
        }

        for _ in 0..4 {
            let sched = Arc::clone(&sched);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                for _ in 0..10 {
                    let job = {
                        let mut s = sched.lock().unwrap();
                        s.dispatch_one()
                    };
                    if let Some(job) = job {
                        thread::sleep(Duration::from_millis(1));
                        let mut s = sched.lock().unwrap();
                        assert!(s.running_len() <= 2);
                        s.complete_success(job.id);
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        // Drain any leftover under the mutex with sequential takes
        loop {
            let job = {
                let mut s = sched.lock().unwrap();
                s.dispatch_one()
            };
            let Some(job) = job else {
                break;
            };
            let mut s = sched.lock().unwrap();
            s.complete_success(job.id);
        }

        let s = sched.lock().unwrap();
        assert_eq!(s.running_len(), 0);
        let snap = s.status_snapshot();
        assert_eq!(snap.succeeded, 20);
        assert_eq!(snap.pending, 0);
    }

    #[test]
    fn set_options_updates_concurrency_and_max_attempts() {
        let q = TaskQueue::with_options(2, 3);
        q.set_options(4, 5).expect("set");
        assert_eq!(q.max_attempts(), 5);
        let status = q.status().expect("status");
        assert_eq!(status.concurrency, 4);
        // Clamp extremes
        q.set_options(99, 0).expect("clamp");
        assert_eq!(q.status().unwrap().concurrency, 16);
        assert_eq!(q.max_attempts(), 1);
    }

    #[test]
    fn scheduler_set_concurrency_raises_dispatch_cap() {
        let mut s = Scheduler::new(1);
        s.enqueue(pipeline_kind(1), None, 3);
        s.enqueue(pipeline_kind(2), None, 3);
        assert!(s.dispatch_one().is_some());
        assert!(s.dispatch_one().is_none(), "capped at 1");
        s.set_concurrency(2);
        assert!(s.dispatch_one().is_some(), "raised to 2");
    }

    fn library_with(files: usize) -> (Arc<Mutex<Database>>, Vec<i64>) {
        let db = Database::new(":memory:").unwrap();
        let ids = (0..files)
            .map(|n| db.insert_file(&format!("/videos/{n}.mp4"), 1, None).unwrap())
            .collect();
        (Arc::new(Mutex::new(db)), ids)
    }

    fn run_next(
        queue: &TaskQueue,
        db: &Arc<Mutex<Database>>,
        settings: &crate::settings::SettingsStore,
    ) -> Option<JobRecord> {
        let job = queue.inner.lock().unwrap().scheduler.dispatch_one()?;
        let load = || settings.load();
        let outcome =
            execute_job(&job, None, &load, db, &PathSuppression::default(), &AtomicBool::new(false));
        let mut guard = queue.inner.lock().unwrap();
        let (record, pruned, _) = apply_exec_outcome(&mut guard.scheduler, &job, outcome);
        assert!(pruned.is_empty() || record.as_ref().unwrap().state == JobState::Succeeded);
        record
    }

    /// They used to fail at once, and all but the newest 200 were deleted
    #[test]
    fn jobs_wait_while_the_settings_cannot_be_read() {
        let dir = crate::test_dir();
        let settings = crate::settings::SettingsStore::new(&dir);
        std::fs::write(dir.join("settings.json"), "{broken").unwrap();
        let (db, ids) = library_with(max_terminal_jobs + 50);
        let queue = TaskQueue::with_concurrency(1);
        queue.bind_database(Arc::clone(&db)).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        for (n, id) in ids.iter().enumerate() {
            let flag = (n == 7).then(|| Arc::clone(&stop));
            queue.enqueue(pipeline_kind(*id), flag).unwrap();
        }
        let phash = JobKind::Phash { file_id: ids[3], path: dir.join("gone.mp4") };
        queue.enqueue(phash, None).unwrap();

        let expire = || {
            queue.inner.lock().unwrap().scheduler.pipelines_wait_until = Some(Instant::now());
        };
        for _ in 0..5 {
            let first = run_next(&queue, &db, &settings).expect("a look at the settings");
            assert_eq!((first.id, first.state, first.attempts), (1, JobState::Queued, 0));
            assert!(first.error.unwrap().contains("設定檔內容有誤"));
            // Until the next look only work without settings goes on, and what is cancelled
            while let Some(done) = run_next(&queue, &db, &settings) {
                assert!(matches!(done.kind, JobKind::Phash { .. }), "{done:?}");
            }
            expire();
        }
        run_next(&queue, &db, &settings).unwrap();
        stop.store(true, Ordering::SeqCst);
        let cancelled = run_next(&queue, &db, &settings).expect("cancelling does not wait");
        assert_eq!((cancelled.id, cancelled.state), (8, JobState::Cancelled));
        let status = queue.status().unwrap();
        assert_eq!((status.pending, status.failed), (ids.len() - 1, 0));

        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        expire();
        let mut done = 0;
        while let Some(job) = run_next(&queue, &db, &settings) {
            assert_eq!(job.state, JobState::Succeeded);
            done += 1;
        }
        assert_eq!(done, ids.len() - 1);
    }

    fn move_kind(file_id: i64) -> JobKind {
        let options =
            PipelineOptions { enable_scrape: false, enable_move: true, enable_preview: false };
        JobKind::Pipeline { file_id, options }
    }

    fn reloaded(db: &Arc<Mutex<Database>>) -> TaskQueue {
        let queue = TaskQueue::with_concurrency(3);
        queue.bind_database(Arc::clone(db)).unwrap();
        queue
    }

    /// The defaults do not know the output folder or the excluded folders of the user
    #[test]
    fn resetting_the_settings_stops_the_moves_that_wait_for_them() {
        let dir = crate::test_dir();
        std::fs::write(dir.join("settings.json"), "{broken").unwrap();
        let settings = Mutex::new(crate::settings::SettingsStore::new(&dir));
        let (db, files) = library_with(7);
        let queue = reloaded(&db);
        let moves: Vec<u64> =
            files[..6].iter().map(|id| queue.enqueue(move_kind(*id), None).unwrap()).collect();
        let harmless = queue.enqueue(pipeline_kind(files[6]), None).unwrap();

        // One worker has just been told that there are no settings, another one still asks
        let claim = || queue.inner.lock().unwrap().scheduler.dispatch_one().unwrap();
        let (told, asking) = (claim(), claim());
        let run = |job: &JobRecord| {
            let load = || settings.lock().unwrap().load();
            execute_job(job, None, &load, &db, &PathSuppression::default(), &AtomicBool::new(false))
        };
        let not_ready = run(&told);
        assert!(matches!(not_ready, ExecOutcome::NotReady { .. }));

        let reset = crate::commands::reset_broken_settings(&settings, &queue).unwrap();
        assert_eq!(reset.stopped_jobs, 4);
        assert!(reset.kept.unwrap().ends_with("settings.json.bak"));
        // Closed right now, and all jobs done: nothing moves in either case
        let snapshot = reloaded(&db).status().unwrap();
        assert_eq!((snapshot.pending, snapshot.failed), (1, 6));
        for (job, outcome) in [(&told, not_ready), (&asking, run(&asking))] {
            let mut guard = queue.inner.lock().unwrap();
            let (done, _, logs) = apply_exec_outcome(&mut guard.scheduler, job, outcome);
            assert!(!logs);
            persist_job_state(&db, &done.unwrap()).unwrap();
        }
        let store = settings.lock().unwrap();
        assert_eq!(run_next(&queue, &db, &store).unwrap().id, harmless);
        assert!(run_next(&queue, &db, &store).is_none());
        for queue in [&queue, &reloaded(&db)] {
            for id in &moves {
                let guard = queue.inner.lock().unwrap();
                let job = guard.scheduler.get(*id).unwrap();
                assert!(job.waits_for_retry());
                assert_eq!(job.error.as_deref(), Some(stopped_by_reset));
            }
        }

        // With the settings back the user retries them
        for id in &moves {
            queue.retry(*id).unwrap();
            let job = run_next(&queue, &db, &store).unwrap();
            assert_ne!(job.error.as_deref(), Some(stopped_by_reset));
        }
    }

    #[test]
    fn a_reset_that_fails_leaves_the_moves_waiting() {
        let dir = crate::test_dir();
        let file = dir.join("settings.json");
        std::fs::write(&file, "{broken").unwrap();
        let settings = Mutex::new(crate::settings::SettingsStore::new(&dir));
        let (db, files) = library_with(5);
        let queue = reloaded(&db);
        let ids: Vec<u64> = files
            .iter()
            .enumerate()
            .map(|(n, id)| if n == 2 { pipeline_kind(*id) } else { move_kind(*id) })
            .map(|kind| queue.enqueue(kind, None).unwrap())
            .collect();
        // One is with a worker, who then hears that there are no settings
        let asking = queue.inner.lock().unwrap().scheduler.dispatch_one().unwrap();
        let sql = |sql: &str| db.lock().unwrap().conn.execute_batch(sql).unwrap();
        let all_wait = |queue: &TaskQueue| {
            let guard = queue.inner.lock().unwrap();
            let waiting: Vec<u64> = guard.scheduler.pending.iter().copied().collect();
            assert_eq!(waiting, ids[ids.len() - waiting.len()..], "in the old order");
            assert!(waiting.len() >= 4);
            for id in &ids {
                let job = guard.scheduler.get(*id).unwrap();
                assert!(job.error.is_none() && !job.was_stopped(), "{job:?}");
                assert!(matches!(job.state, JobState::Queued | JobState::Running));
            }
        };
        let reset = || crate::commands::reset_broken_settings(&settings, &queue);

        sql("CREATE TRIGGER full BEFORE UPDATE ON Jobs BEGIN SELECT RAISE(ABORT, 'disk full'); END;");
        assert!(reset().unwrap_err().contains("disk full"));
        sql("DROP TRIGGER full;");
        all_wait(&queue);
        all_wait(&reloaded(&db));

        // The jobs are stopped, then the file cannot be renamed
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let allow = |mode| {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            allow(0o555);
            let error = reset();
            allow(0o755);
            assert!(error.unwrap_err().contains("改名"));
            assert!(file.exists());
            all_wait(&queue);
            all_wait(&reloaded(&db));
        }

        // The worker hears it while the jobs are stopped
        let stopped = queue.stop_moves_before_reset().unwrap();
        {
            let mut guard = queue.inner.lock().unwrap();
            let not_ready = ExecOutcome::NotReady { reason: "broken".into() };
            apply_exec_outcome(&mut guard.scheduler, &asking, not_ready);
        }
        queue.undo_stop(&stopped).unwrap();
        all_wait(&queue);
        assert_eq!(queue.status().unwrap().pending, ids.len());

        let done = reset().unwrap();
        assert_eq!(done.stopped_jobs, 4);
        let status = reloaded(&db).status().unwrap();
        assert_eq!((status.pending, status.failed), (1, 4));
        assert_eq!(status.jobs.iter().filter(|job| job.stopped_by_reset).count(), 4);
    }

    /// After a reset the user scans again, which only makes previews
    #[test]
    fn a_job_that_does_less_leaves_the_stopped_move_to_be_retried() {
        let (db, files) = library_with(1);
        let queue = reloaded(&db);
        let options = |enable_scrape, enable_move, enable_preview| PipelineOptions {
            enable_scrape,
            enable_move,
            enable_preview,
        };
        let add = |options| queue.enqueue_pipeline(files[0], options, None).unwrap();
        let stopped = add(options(false, true, false));
        assert_eq!(queue.stop_moves_before_reset().unwrap().count(), 1);
        add(options(true, false, true));
        for queue in [&queue, &reloaded(&db)] {
            let jobs = queue.status().unwrap().jobs;
            let job = jobs.iter().find(|job| job.job_id == stopped).expect("still there");
            assert!(job.stopped_by_reset && job.retryable);
        }
        reloaded(&db).retry(stopped).unwrap();
        queue.retry(stopped).unwrap();

        // Everything the old one would do, and more
        queue.stop_moves_before_reset().unwrap();
        add(options(false, true, true));
        for queue in [&queue, &reloaded(&db)] {
            assert!(queue.inner.lock().unwrap().scheduler.get(stopped).is_none());
        }
    }

    #[test]
    fn a_job_retried_while_its_file_is_queued_again_keeps_its_place() {
        let mut s = Scheduler::new(1);
        let old = s.enqueue(pipeline_kind(7), None, 3);
        s.dispatch_one().unwrap();
        s.complete_failed(old, "busy".into(), true);
        // enqueue() has noted the old job, and waits for the database
        let replaced = s.replaced_by(&pipeline_kind(7));
        assert_eq!(replaced, [old]);
        s.retry(old).unwrap();
        let running = s.dispatch_one().unwrap();
        let new = JobRecord { id: old + 1, state: JobState::Queued, ..running };
        s.ingest_instead_of(new, &replaced);
        assert_eq!(s.get(old).unwrap().state, JobState::Running);
        s.complete_success(old).unwrap();
        assert_eq!(s.dispatch_one().unwrap().id, old + 1);

        // And if a record is lost all the same
        s.jobs.remove(&(old + 1));
        assert!(s.complete_success(old + 1).is_none());
        s.enqueue(pipeline_kind(7), None, 3);
        assert!(s.dispatch_one().is_some(), "the place and the file are free");
    }

    #[test]
    fn failed_jobs_of_videos_that_left_the_library_are_dropped_on_load() {
        let (db, files) = library_with(2);
        let queue = reloaded(&db);
        for id in &files {
            queue.enqueue(move_kind(*id), None).unwrap();
        }
        queue.stop_moves_before_reset().unwrap();
        db.lock().unwrap().delete_file_record(files[0]).unwrap();
        let left: Vec<i64> =
            reloaded(&db).status().unwrap().jobs.iter().map(|job| job.file_id).collect();
        assert_eq!(left, files[1..]);
        assert_eq!(db.lock().unwrap().list_jobs_with_status(&["failed"]).unwrap().len(), 1);
    }

    #[test]
    fn moves_keep_waiting_when_the_broken_settings_file_is_deleted() {
        let dir = crate::test_dir();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{broken").unwrap();
        let (db, files) = library_with(1);
        reloaded(&db).enqueue(move_kind(files[0]), None).unwrap();
        // Another queue and store each time, as after a restart
        let look = || {
            let settings = crate::settings::SettingsStore::new(&dir);
            run_next(&reloaded(&db), &db, &settings).unwrap()
        };
        assert_eq!(look().state, JobState::Queued);
        std::fs::remove_file(&path).unwrap();
        for _ in 0..2 {
            let waiting = look();
            assert_eq!(waiting.state, JobState::Queued);
            assert!(waiting.error.unwrap().contains("不見了"));
        }
        std::fs::write(&path, "{}").unwrap();
        let started = look().error;
        assert!(!started.unwrap_or_default().contains("設定檔"), "it runs again");
    }

    /// It stays in the queue until its turn, but would leave the file unread
    #[test]
    fn a_cancelled_job_does_not_stand_for_a_new_one() {
        let mut s = Scheduler::new(1);
        let stop = Arc::new(AtomicBool::new(false));
        let options = PipelineOptions::default();
        let kind = JobKind::Pipeline { file_id: 1, options: options.clone() };
        s.enqueue(kind, Some(Arc::clone(&stop)), 3);
        let active = |s: &Scheduler| {
            let nothing_left = s.steps_left(1, &options).is_noop();
            [s.has_active_job(1), s.has_active_pipeline(1), nothing_left]
        };
        assert_eq!(active(&s), [true; 3]);
        stop.store(true, Ordering::SeqCst);
        assert_eq!(active(&s), [false; 3]);
    }

    #[test]
    fn failures_the_user_can_retry_are_kept_until_the_file_gets_a_new_job() {
        let (db, files) = library_with(max_terminal_jobs + 50);
        let queue = reloaded(&db);
        let fail = |id: u64, retryable: bool| {
            let mut guard = queue.inner.lock().unwrap();
            guard.scheduler.pending.retain(|pending| *pending != id);
            let (job, pruned) =
                guard.scheduler.complete_failed(id, "busy".into(), retryable).unwrap();
            persist_job_state(&db, &job).unwrap();
            delete_pruned_job_ids(&db, &pruned).unwrap();
        };
        let failed: Vec<u64> =
            files.iter().map(|id| queue.enqueue(pipeline_kind(*id), None).unwrap()).collect();
        failed.iter().for_each(|id| fail(*id, true));
        // Those that are really over do not push them out, and are still limited
        for id in &files {
            let phash = JobKind::Phash { file_id: *id, path: PathBuf::from("/gone.mp4") };
            fail(queue.enqueue(phash, None).unwrap(), false);
        }
        let after_restart = reloaded(&db);
        for queue in [&queue, &after_restart] {
            let guard = queue.inner.lock().unwrap();
            assert!(failed.iter().all(|id| guard.scheduler.get(*id).is_some()));
            assert_eq!(guard.scheduler.jobs.len(), failed.len() + max_terminal_jobs);
        }

        // Selected again instead of retried
        let new = after_restart.enqueue(pipeline_kind(files[0]), None).unwrap();
        for queue in [&after_restart, &reloaded(&db)] {
            let guard = queue.inner.lock().unwrap();
            assert!(guard.scheduler.get(failed[0]).is_none());
            assert!(guard.scheduler.get(new).is_some() && guard.scheduler.get(failed[1]).is_some());
        }
        for id in &failed[1..] {
            after_restart.retry(*id).unwrap();
        }
        assert_eq!(after_restart.status().unwrap().pending, files.len());
    }

    fn pipeline_result(scrape: Option<&str>, others: &[&str]) -> pipeline::PipelineResult {
        pipeline::PipelineResult {
            scrape_ok: scrape.map(|_| false),
            moved_to: None,
            preview_path: None,
            final_status: String::new(),
            errors: scrape.iter().chain(others).map(|e| e.to_string()).collect(),
            scrape_error: scrape.map(str::to_string),
            aborted: false,
        }
    }

    /// One rule for a busy source, a wrong key, no match and nothing set up
    #[test]
    fn a_failed_scrape_is_only_repeated_by_hand() {
        let (db, ids) = library_with(1);
        let settings = crate::settings::SettingsStore::new(&crate::test_dir());
        let wanted = PipelineOptions { enable_scrape: true, enable_move: false, enable_preview: false };
        let kind = JobKind::Pipeline { file_id: ids[0], options: wanted };
        let mut s = Scheduler::new(1);

        let id = s.enqueue(kind.clone(), None, 3);
        let job = s.dispatch_one().unwrap();
        let outcome = outcome_of(pipeline_result(Some("scrape: busy"), &[]), None, false);
        let (failed, _, logs) = apply_exec_outcome(&mut s, &job, outcome);
        let failed = failed.unwrap();
        assert_eq!((failed.state, failed.attempts), (JobState::Failed, 1));
        assert!(failed.retryable && !logs, "the scrape step has written its error already");
        assert!(s.dispatch_one().is_none());
        s.retry(id).unwrap();
        assert_eq!(s.dispatch_one().unwrap().failed_scrape, None, "asks the sources again");
        s.complete_success(id);

        // Another step failed as well: that one is repeated, the sources are left alone
        s.enqueue(kind, None, 3);
        let job = s.dispatch_one().unwrap();
        let both = pipeline_result(Some("scrape: busy"), &["move: drive away"]);
        let (again, _, _) = apply_exec_outcome(&mut s, &job, outcome_of(both, None, false));
        assert_eq!(again.unwrap().state, JobState::Queued);
        let job = s.dispatch_one().unwrap();
        let load = || settings.load();
        let outcome =
            execute_job(&job, None, &load, &db, &PathSuppression::default(), &AtomicBool::new(false));
        assert!(matches!(&outcome, ExecOutcome::LeftToUser { error } if error == "scrape: busy"));

        // Several matches wait for the user, which is no failure
        let outcome = outcome_of(pipeline_result(Some("scrape: choose"), &[]), None, true);
        assert!(matches!(outcome, ExecOutcome::Success));
    }
}
