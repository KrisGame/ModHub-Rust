use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::broadcast;
use tokio::task::AbortHandle;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::error::{AppError, ErrorCode};

pub const CHANGED_EVENT: &str = "job:changed";
const ACTIVE_LIMIT: usize = 2;
const HISTORY_LIMIT: usize = 64;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

pub type JobId = Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobProgress {
    #[default]
    Indeterminate,
    Determinate {
        percent: Percent,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Percent(u8);

impl Percent {
    pub fn new(value: u8) -> Option<Self> {
        (value <= 100).then_some(Self(value))
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobState {
    Running,
    Cancelling,
    Succeeded,
    Failed { error: AppError },
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobSnapshot {
    id: JobId,
    state: JobState,
    progress: JobProgress,
    started_at: u64,
    updated_at: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobList {
    sequence: u64,
    jobs: Vec<JobSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobChanged {
    schema_version: u8,
    sequence: u64,
    timestamp: u64,
    entity_id: JobId,
    job: JobSnapshot,
    evicted_id: Option<JobId>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelResult {
    Requested,
    AlreadyRequested,
    AlreadyFinished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Completed,
    Cancelled,
}

#[derive(Clone)]
pub struct JobManager(Arc<Inner>);

struct Inner {
    state: Mutex<Registry>,
    tracker: TaskTracker,
    events: broadcast::Sender<JobChanged>,
}

#[derive(Default)]
struct Registry {
    closing: bool,
    sequence: u64,
    active: HashMap<JobId, ActiveJob>,
    history: VecDeque<JobSnapshot>,
}

struct ActiveJob {
    snapshot: JobSnapshot,
    cancellation: CancellationToken,
    abort: AbortHandle,
    last_progress_event: Option<Instant>,
    progress_dirty: bool,
}

pub struct JobContext {
    id: JobId,
    manager: Weak<Inner>,
    cancellation: CancellationToken,
}

impl JobContext {
    pub fn child_cancellation_token(&self) -> CancellationToken {
        self.cancellation.child_token()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    pub fn report_progress(&self, progress: JobProgress) {
        if let Some(manager) = self.manager.upgrade() {
            JobManager(manager).report_progress(self.id, progress);
        }
    }
}

impl Registry {
    fn change(&mut self, job: JobSnapshot, evicted_id: Option<JobId>) -> JobChanged {
        self.sequence += 1;
        JobChanged {
            schema_version: 1,
            sequence: self.sequence,
            timestamp: job.updated_at,
            entity_id: job.id,
            job,
            evicted_id,
        }
    }
}

impl JobManager {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(32);
        Self(Arc::new(Inner {
            state: Mutex::new(Registry::default()),
            tracker: TaskTracker::new(),
            events,
        }))
    }

    fn state(&self) -> MutexGuard<'_, Registry> {
        self.0.state.lock().expect("job registry mutex poisoned")
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JobChanged> {
        self.0.events.subscribe()
    }

    fn publish(&self, state: &mut Registry, job: JobSnapshot) {
        let _ = self.0.events.send(state.change(job, None));
    }

    /// Run on the Tauri Tokio runtime. Workers own their resources and must
    /// yield, observe cancellation and join any scoped work before returning.
    /// Report Completed if irreversible work has already been committed.
    pub fn start<F, Fut>(&self, operation: F) -> Result<JobId, AppError>
    where
        F: FnOnce(JobContext) -> Fut + Send + 'static,
        Fut: Future<Output = Result<JobOutcome, AppError>> + Send + 'static,
    {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| AppError::new(ErrorCode::JobUnavailable, "start_job"))?;
        let mut state = self.state();
        if state.closing {
            return Err(AppError::new(ErrorCode::JobUnavailable, "start_job"));
        }
        if state.active.len() >= ACTIVE_LIMIT {
            return Err(AppError::new(ErrorCode::JobCapacity, "start_job"));
        }

        let id = Uuid::new_v4();
        let cancellation = CancellationToken::new();
        let context = JobContext {
            id,
            manager: Arc::downgrade(&self.0),
            cancellation: cancellation.clone(),
        };
        let mut worker = self
            .0
            .tracker
            .spawn_on(async move { operation(context).await }, &runtime);
        let timestamp = now_ms();
        let snapshot = JobSnapshot {
            id,
            state: JobState::Running,
            progress: JobProgress::Indeterminate,
            started_at: timestamp,
            updated_at: timestamp,
        };
        state.active.insert(
            id,
            ActiveJob {
                snapshot: snapshot.clone(),
                cancellation,
                abort: worker.abort_handle(),
                last_progress_event: None,
                progress_dirty: false,
            },
        );
        self.publish(&mut state, snapshot);
        let manager = self.clone();
        self.0.tracker.spawn_on(
            async move {
                let result = loop {
                    if let Ok(result) = tokio::time::timeout(PROGRESS_INTERVAL, &mut worker).await {
                        break result;
                    }
                    manager.publish_progress(id);
                };
                let result = match result {
                    Ok(result) => result,
                    Err(error) if error.is_cancelled() => {
                        Err(AppError::new(ErrorCode::JobInterrupted, "run_job"))
                    }
                    Err(_) => Err(AppError::new(ErrorCode::JobFailed, "run_job")),
                };
                manager.finish(id, result);
            },
            &runtime,
        );
        Ok(id)
    }

    pub fn get(&self, id: JobId) -> Result<JobSnapshot, AppError> {
        let state = self.state();
        state
            .active
            .get(&id)
            .map(|job| &job.snapshot)
            .or_else(|| state.history.iter().find(|job| job.id == id))
            .cloned()
            .ok_or_else(|| AppError::new(ErrorCode::JobNotFound, "get_job"))
    }

    pub fn list(&self) -> JobList {
        let state = self.state();
        let mut active: Vec<_> = state
            .active
            .values()
            .map(|job| job.snapshot.clone())
            .collect();
        active.sort_unstable_by_key(|job| (job.started_at, job.id));
        active.extend(state.history.iter().cloned());
        JobList {
            sequence: state.sequence,
            jobs: active,
        }
    }

    pub fn cancel(&self, id: JobId) -> Result<CancelResult, AppError> {
        let mut state = self.state();
        let Some(job) = state.active.get_mut(&id) else {
            return if state.history.iter().any(|job| job.id == id) {
                Ok(CancelResult::AlreadyFinished)
            } else {
                Err(AppError::new(ErrorCode::JobNotFound, "cancel_job"))
            };
        };
        if matches!(job.snapshot.state, JobState::Cancelling) {
            return Ok(CancelResult::AlreadyRequested);
        }
        job.snapshot.state = JobState::Cancelling;
        job.snapshot.updated_at = now_ms();
        job.cancellation.cancel();
        let snapshot = job.snapshot.clone();
        self.publish(&mut state, snapshot);
        Ok(CancelResult::Requested)
    }

    fn report_progress(&self, id: JobId, progress: JobProgress) {
        let mut state = self.state();
        let Some(job) = state.active.get_mut(&id) else {
            return;
        };
        if !matches!(job.snapshot.state, JobState::Running) || job.snapshot.progress == progress {
            return;
        }
        job.snapshot.progress = progress;
        job.snapshot.updated_at = now_ms();
        job.progress_dirty = true;
        if let Some(snapshot) = Self::due_progress(job) {
            self.publish(&mut state, snapshot);
        }
    }

    fn publish_progress(&self, id: JobId) {
        let mut state = self.state();
        if let Some(snapshot) = state.active.get_mut(&id).and_then(Self::due_progress) {
            self.publish(&mut state, snapshot);
        }
    }

    fn due_progress(job: &mut ActiveJob) -> Option<JobSnapshot> {
        let now = Instant::now();
        if !matches!(job.snapshot.state, JobState::Running)
            || !job.progress_dirty
            || job
                .last_progress_event
                .is_some_and(|last| now.duration_since(last) < PROGRESS_INTERVAL)
        {
            return None;
        }
        job.last_progress_event = Some(now);
        job.progress_dirty = false;
        Some(job.snapshot.clone())
    }

    fn finish(&self, id: JobId, result: Result<JobOutcome, AppError>) {
        let mut state = self.state();
        let Some(job) = state.active.remove(&id) else {
            return;
        };
        let mut snapshot = job.snapshot;
        snapshot.state = match result {
            Err(error) => JobState::Failed { error },
            Ok(JobOutcome::Cancelled) => JobState::Cancelled,
            Ok(JobOutcome::Completed) => JobState::Succeeded,
        };
        snapshot.updated_at = now_ms();
        state.history.push_front(snapshot.clone());
        let evicted = if state.history.len() > HISTORY_LIMIT {
            state.history.pop_back().map(|job| job.id)
        } else {
            None
        };
        let _ = self.0.events.send(state.change(snapshot, evicted));
    }

    pub async fn shutdown(&self) {
        self.shutdown_with_grace(SHUTDOWN_GRACE).await;
    }

    async fn shutdown_with_grace(&self, grace: Duration) {
        let ids = {
            let mut state = self.state();
            state.closing = true;
            self.0.tracker.close();
            state.active.keys().copied().collect::<Vec<_>>()
        };
        for id in ids {
            let _ = self.cancel(id);
        }
        if tokio::time::timeout(grace, self.0.tracker.wait())
            .await
            .is_err()
        {
            for job in self.state().active.values() {
                job.abort.abort();
            }
            self.0.tracker.wait().await;
        }
    }
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests;
