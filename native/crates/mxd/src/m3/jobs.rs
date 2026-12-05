//! Long-running operations with progress (protocols.md §5.1 feature `jobs`):
//! `job.list`, `job.cancel`, and `job` events on the `jobs` topic.
//!
//! ```ignore
//! let job = m3::jobs::spawn(d, "clone", "Cloning me/app", |ctx| async move {
//!     ctx.progress("Receiving objects", Some(0.4));
//!     if ctx.is_cancelled() { return Err(ApiError::invalid_state("cancelled")) }
//!     Ok(Some(json!({"repoId": id})))
//! });
//! ```
//!
//! A job is cancelled cooperatively: `job.cancel` flips [`JobCtx::cancelled`];
//! whatever the job returns afterwards records it as `cancelled`. Finished
//! jobs are kept for an hour.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mx_proto::ErrorReason;
use mx_proto::local::IdParams;
use mx_proto::m3::shared::{Job, JobListParams, JobListResult, JobProgress, JobState, ResultError};
use mx_proto::{EventBody, Topic};
use serde_json::Value;
use tokio::sync::watch;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Finished jobs are listed this long.
pub const KEEP_FINISHED: Duration = Duration::from_secs(3600);

struct Entry {
    job: Job,
    cancellable: bool,
    cancel: watch::Sender<bool>,
    finished: Option<Instant>,
}

/// Every job of this daemon process.
#[derive(Default)]
pub struct Jobs {
    jobs: Mutex<HashMap<String, Entry>>,
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The jobs, newest first: running ones, plus finished ones (≤ 1 h old)
    /// when asked.
    pub fn list(&self, kind: Option<&str>, include_finished: bool) -> Vec<Job> {
        let mut m = self.lock();
        m.retain(|_, e| e.finished.is_none_or(|t| t.elapsed() < KEEP_FINISHED));
        let mut jobs: Vec<Job> = m
            .values()
            .filter(|e| include_finished || e.finished.is_none())
            .filter(|e| kind.is_none_or(|k| e.job.kind == k))
            .map(|e| e.job.clone())
            .collect();
        jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at).then(b.id.cmp(&a.id)));
        jobs
    }

    pub fn get(&self, id: &str) -> Option<Job> {
        self.lock().get(id).map(|e| e.job.clone())
    }

    /// Updates a job and returns the new value (None when unknown).
    fn update(&self, id: &str, f: impl FnOnce(&mut Entry)) -> Option<Job> {
        let mut m = self.lock();
        let e = m.get_mut(id)?;
        f(e);
        Some(e.job.clone())
    }
}

/// What a running job gets.
#[derive(Clone)]
pub struct JobCtx {
    pub id: String,
    d: Arc<Daemon>,
    cancel: watch::Receiver<bool>,
}

impl JobCtx {
    /// Reports progress (published on `jobs`).
    pub fn progress(&self, message: impl Into<String>, fraction: Option<f64>) {
        progress(&self.d, &self.id, message, fraction);
    }

    /// Whether `job.cancel` was called.
    pub fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// Resolves once `job.cancel` is called.
    pub async fn cancelled(&self) {
        let mut rx = self.cancel.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    pub fn daemon(&self) -> &Arc<Daemon> {
        &self.d
    }
}

fn publish(d: &Daemon, job: Job) {
    d.hub.publish(Topic::Jobs, EventBody::Job { job });
}

/// Starts a cancellable job. `f` returns the job's `result` (per kind).
pub fn spawn<F, Fut>(d: &Arc<Daemon>, kind: &str, title: impl Into<String>, f: F) -> Job
where
    F: FnOnce(JobCtx) -> Fut + Send + 'static,
    Fut: Future<Output = ApiResult<Option<Value>>> + Send + 'static,
{
    spawn_with(d, kind, title, true, f)
}

/// Starts a job; `cancellable: false` makes `job.cancel` answer
/// `INVALID_STATE` `kind: "notCancellable"`.
pub fn spawn_with<F, Fut>(
    d: &Arc<Daemon>,
    kind: &str,
    title: impl Into<String>,
    cancellable: bool,
    f: F,
) -> Job
where
    F: FnOnce(JobCtx) -> Fut + Send + 'static,
    Fut: Future<Output = ApiResult<Option<Value>>> + Send + 'static,
{
    let id = crate::new_id();
    let job = Job {
        id: id.clone(),
        kind: kind.to_owned(),
        title: title.into(),
        state: JobState::Running,
        progress: None,
        error: None,
        result: None,
        started_at: crate::now_ms(),
        ended_at: None,
    };
    let (cancel, cancel_rx) = watch::channel(false);
    d.m3.jobs.lock().insert(
        id.clone(),
        Entry {
            job: job.clone(),
            cancellable,
            cancel,
            finished: None,
        },
    );
    tracing::info!(job = %id, kind, "job started: {}", job.title);
    publish(d, job.clone());
    let ctx = JobCtx {
        id: id.clone(),
        d: d.clone(),
        cancel: cancel_rx,
    };
    let d2 = d.clone();
    tokio::spawn(async move {
        let cancelled = ctx.cancel.clone();
        let r = f(ctx).await;
        let was_cancelled = *cancelled.borrow();
        let done = d2.m3.jobs.update(&id, |e| {
            e.finished = Some(Instant::now());
            e.job.ended_at = Some(crate::now_ms());
            match r {
                _ if was_cancelled => e.job.state = JobState::Cancelled,
                Ok(result) => {
                    e.job.state = JobState::Succeeded;
                    e.job.result = result;
                }
                Err(err) => {
                    e.job.state = JobState::Failed;
                    e.job.error = Some(result_error(&err));
                    // M4 git: a failed job may still carry its result
                    // (`data.jobResult`; a restack stopped by a conflict).
                    e.job.result = err
                        .0
                        .data
                        .as_ref()
                        .and_then(|d| d.get(JOB_RESULT_KEY))
                        .cloned();
                }
            }
        });
        if let Some(job) = done {
            tracing::info!(job = %job.id, "job ended: {:?}", job.state);
            publish(&d2, job);
        }
    });
    job
}

/// Reports a job's progress.
pub fn progress(d: &Daemon, id: &str, message: impl Into<String>, fraction: Option<f64>) {
    let message = message.into();
    let job = d.m3.jobs.update(id, |e| {
        if e.finished.is_none() {
            e.job.progress = Some(JobProgress {
                message,
                fraction: fraction.map(|f| f.clamp(0.0, 1.0)),
            });
        }
    });
    if let Some(job) = job.filter(|j| j.state == JobState::Running) {
        publish(d, job);
    }
}

/// M4 git: the error data key whose value becomes a failed job's `result`.
pub const JOB_RESULT_KEY: &str = "jobResult";

/// An [`ApiError`] as a job or bulk-result error.
pub fn result_error(e: &ApiError) -> ResultError {
    ResultError {
        reason: e
            .reason()
            .map(|r| r.as_str().to_owned())
            .unwrap_or_else(|| ErrorReason::Internal.as_str().to_owned()),
        kind: e.kind().map(str::to_owned),
        message: e.message().to_owned(),
    }
}

/// `job.cancel`.
pub fn cancel(d: &Daemon, id: &str) -> ApiResult<()> {
    let m = d.m3.jobs.lock();
    let e = m
        .get(id)
        .ok_or_else(|| ApiError::not_found(format!("job {id} not found")))?;
    if e.finished.is_some() {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "finished",
            "the job already finished",
        ));
    }
    if !e.cancellable {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "notCancellable",
            "this job can't be cancelled",
        ));
    }
    let _ = e.cancel.send(true);
    tracing::info!(job = %id, "job cancel requested");
    Ok(())
}

pub(super) async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "job.list" => params::<JobListParams>(p).and_then(|p| {
            to_value(JobListResult {
                jobs: d
                    .m3
                    .jobs
                    .list(p.kind.as_deref(), p.include_finished.unwrap_or(false)),
            })
        }),
        "job.cancel" => params::<IdParams>(p)
            .and_then(|p| cancel(d, &p.id))
            .and_then(|()| to_value(mx_proto::local::Empty {})),
        _ => return None,
    })
}

pub(super) fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![mx_proto::features::m3::JOBS]
}

pub(super) fn start(_d: &Arc<Daemon>) {}

/// Signals every running job to cancel.
pub(super) async fn shutdown(d: &Arc<Daemon>) {
    for e in d.m3.jobs.lock().values() {
        if e.finished.is_none() && e.cancellable {
            let _ = e.cancel.send(true);
        }
    }
}
