//! Centralized durable Download Manager built over `JobManager`, `Storage`,
//! `AppPaths`, `providers::http` helpers, and bounded streaming HTTP I/O
//! (§11.1–11.2, DL-01–04).

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::{Read, Seek, SeekFrom, Write},
    net::{SocketAddr, ToSocketAddrs},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use modhub::{
    downloads::{
        DownloadAction, DownloadChangedEvent, DownloadFailureView, DownloadId, DownloadItemView,
        DownloadPool, DownloadProgress, DownloadQueueSnapshot, DownloadQueueSummary,
        DownloadRequest, DownloadSource, DownloadState, ExpectedHashes, FailureReason,
        IntegrityLevel, PartialCheckOutcome, RetryPolicy, UrlPolicy, WaiterId, is_public_ip,
        is_strong_etag, sanitize_last_modified, validate_download_request,
        validate_partial_response,
    },
    error::{AppError, ErrorCode},
    jobs::{JobContext, JobId, JobManager, JobOutcome, JobProgress, Percent},
    providers::parse_retry_after,
};
use reqwest::{Client, StatusCode, Url};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    app_paths::{AppPaths, is_disk_full_error},
    storage::{
        Storage,
        downloads::{ArtifactCacheRecord, DownloadRecord, DownloadStore},
    },
};

const USER_AGENT: &str = concat!(
    "KrisGame/ModHub-Rust/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/KrisGame/ModHub-Rust)"
);

pub(crate) trait DiskSpaceChecker: Send + Sync {
    fn available_bytes(&self, paths: &AppPaths) -> Result<u64, AppError>;
}

pub(crate) struct AppPathsDiskSpaceChecker;

impl DiskSpaceChecker for AppPathsDiskSpaceChecker {
    fn available_bytes(&self, paths: &AppPaths) -> Result<u64, AppError> {
        paths.available_disk_bytes()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DownloadConfig {
    pub(crate) max_concurrent_artifacts: usize,
    pub(crate) max_concurrent_icons: usize,
    pub(crate) max_queue_items: usize,
    pub(crate) max_artifact_bytes: u64,
    pub(crate) max_cache_bytes: u64,
    pub(crate) min_free_disk_margin: u64,
    pub(crate) request_timeout: Duration,
    pub(crate) progress_event_interval: Duration,
    pub(crate) progress_persist_interval: Duration,
    pub(crate) progress_persist_bytes: u64,
    pub(crate) url_policy: UrlPolicy,
    pub(crate) retry_policy: RetryPolicy,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_concurrent_artifacts: 3,
            max_concurrent_icons: 2,
            max_queue_items: 512,
            max_artifact_bytes: 512 * 1024 * 1024,
            max_cache_bytes: 2 * 1024 * 1024 * 1024,
            min_free_disk_margin: 16 * 1024 * 1024,
            request_timeout: Duration::from_secs(30),
            progress_event_interval: Duration::from_millis(200),
            progress_persist_interval: Duration::from_millis(500),
            progress_persist_bytes: 512 * 1024,
            url_policy: UrlPolicy::default(),
            retry_policy: RetryPolicy::default(),
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct EnqueueOutcome {
    pub(crate) item: DownloadItemView,
    pub(crate) waiter_id: Option<WaiterId>,
    pub(crate) deduplicated: bool,
    pub(crate) cache_hit: bool,
}

#[derive(Clone)]
pub(crate) struct DownloadManager(Arc<Inner>);

struct Inner {
    storage: Storage,
    paths: AppPaths,
    jobs: JobManager,
    client: Client,
    config: DownloadConfig,
    disk_checker: Arc<dyn DiskSpaceChecker>,
    artifact_permits: Arc<Semaphore>,
    icon_permits: Arc<Semaphore>,
    runner_notify: Arc<Notify>,
    runner_dirty: AtomicBool,
    shutdown: CancellationToken,
    events: tokio::sync::broadcast::Sender<DownloadChangedEvent>,
    sequence: AtomicU64,
    runtime: Mutex<RuntimeState>,
    queue_control: tokio::sync::Mutex<()>,
    cache_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Default)]
struct RuntimeState {
    runner_active: bool,
    runner_job_id: Option<JobId>,
    items: HashMap<DownloadId, ItemControl>,
    waiters: HashMap<DownloadId, HashMap<WaiterId, DownloadWaiter>>,
    pinned_waiters: HashMap<DownloadId, HashSet<WaiterId>>,
    committed_pins: HashMap<DownloadId, HashSet<WaiterId>>,
    pin_pending_commit: HashSet<DownloadId>,
}

struct DownloadWaiter {
    signal: watch::Sender<WaiterSignal>,
    requires_pin: bool,
}

impl RuntimeState {
    fn take_waiter(&mut self, id: DownloadId, waiter: WaiterId) -> Option<DownloadWaiter> {
        let waiters = self.waiters.get_mut(&id)?;
        let removed = waiters.remove(&waiter);
        if waiters.is_empty() {
            self.waiters.remove(&id);
        }
        removed
    }

    fn take_pending_pin(&mut self, id: DownloadId, waiter: WaiterId) -> bool {
        Self::take_pin(&mut self.pinned_waiters, id, waiter)
    }

    fn take_committed_pin(&mut self, id: DownloadId, waiter: WaiterId) -> bool {
        Self::take_pin(&mut self.committed_pins, id, waiter)
    }

    fn take_pin(
        pins: &mut HashMap<DownloadId, HashSet<WaiterId>>,
        id: DownloadId,
        waiter: WaiterId,
    ) -> bool {
        let Some(owners) = pins.get_mut(&id) else {
            return false;
        };
        let removed = owners.remove(&waiter);
        if owners.is_empty() {
            pins.remove(&id);
        }
        removed
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaiterSignal {
    Pending,
    Finished,
    WaiterCancelled,
}

struct ItemControl {
    pause: CancellationToken,
    cancel: CancellationToken,
    pause_closed: bool,
    cancel_closed: bool,
    speed_bps: Option<u64>,
    last_speed_at: Instant,
    bytes_since_speed: u64,
    last_event_at: Option<Instant>,
    live_bytes_downloaded: Option<u64>,
    live_total_bytes: Option<u64>,
}

impl ItemControl {
    fn new() -> Self {
        Self {
            pause: CancellationToken::new(),
            cancel: CancellationToken::new(),
            pause_closed: false,
            cancel_closed: false,
            speed_bps: None,
            last_speed_at: Instant::now(),
            bytes_since_speed: 0,
            last_event_at: None,
            live_bytes_downloaded: None,
            live_total_bytes: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum InterruptKind {
    Shutdown,
    Paused,
    Cancelled,
}

struct VerifiedPart {
    size_bytes: u64,
    sha256: String,
    sha1: String,
    sha512: String,
    integrity_level: IntegrityLevel,
}

#[derive(Debug)]
enum AttemptOutcome {
    CompletedDownload,
    Retryable {
        code: ErrorCode,
        reason: FailureReason,
        retry_after: Option<Duration>,
    },
    PermanentFailure {
        code: ErrorCode,
        reason: FailureReason,
    },
    Interrupted(InterruptKind),
}

#[allow(dead_code)]
impl DownloadManager {
    pub(crate) fn new(storage: Storage, jobs: JobManager) -> Result<Self, AppError> {
        Self::with_config(
            storage,
            jobs,
            DownloadConfig::default(),
            Arc::new(AppPathsDiskSpaceChecker),
        )
    }

    pub(crate) fn with_config(
        storage: Storage,
        jobs: JobManager,
        mut config: DownloadConfig,
        disk_checker: Arc<dyn DiskSpaceChecker>,
    ) -> Result<Self, AppError> {
        config.max_concurrent_artifacts = config.max_concurrent_artifacts.clamp(1, 4);
        config.max_concurrent_icons = config.max_concurrent_icons.clamp(1, 2);
        config.max_queue_items = config.max_queue_items.max(1);

        let mut builder = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(config.request_timeout)
            .connect_timeout(config.request_timeout.min(Duration::from_secs(5)))
            .https_only(!config.url_policy.allow_loopback_http)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy();
        if !config.url_policy.allow_loopback_http {
            builder = builder.dns_resolver(Arc::new(SafePublicDnsResolver));
        }
        #[cfg(test)]
        let builder = if config.url_policy.allow_loopback_http {
            builder.pool_max_idle_per_host(0)
        } else {
            builder
        };
        let client = builder
            .build()
            .map_err(|_| AppError::new(ErrorCode::ProviderUnavailable, "download_client_init"))?;

        let (events, _) = tokio::sync::broadcast::channel(64);
        let paths = storage.paths().clone();

        Ok(Self(Arc::new(Inner {
            storage,
            paths,
            jobs,
            client,
            artifact_permits: Arc::new(Semaphore::new(config.max_concurrent_artifacts)),
            icon_permits: Arc::new(Semaphore::new(config.max_concurrent_icons)),
            config,
            disk_checker,
            runner_notify: Arc::new(Notify::new()),
            runner_dirty: AtomicBool::new(false),
            shutdown: CancellationToken::new(),
            events,
            sequence: AtomicU64::new(0),
            runtime: Mutex::new(RuntimeState::default()),
            queue_control: tokio::sync::Mutex::new(()),
            cache_locks: Mutex::new(HashMap::new()),
        })))
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::broadcast::Receiver<DownloadChangedEvent> {
        self.0.events.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn runner_job_id(&self) -> Option<JobId> {
        self.0.runtime.lock().unwrap().runner_job_id
    }

    pub(crate) fn begin_shutdown(&self) {
        self.0.shutdown.cancel();
        self.0.runner_notify.notify_waiters();
    }

    /// Reconciles unfinished SQLite rows with `staging/` on startup and cleans
    /// orphan `.part` files without following symlinks or reparse points.
    pub(crate) async fn recover_on_startup(&self, resume_queue: bool) -> Result<usize, AppError> {
        let store = self.0.storage.downloads();
        let unfinished = store.list_unfinished_for_recovery().await?;
        let mut active_ids = HashSet::new();
        let mut recovered_runnable = 0usize;

        for record in unfinished {
            active_ids.insert(record.id);
            let part_len = match self.0.paths.stat_download_part(record.id) {
                Ok(len) => len,
                Err(error) => {
                    let _ = store
                        .mark_failed(
                            record.id,
                            ErrorCode::PathInvalid,
                            "error.path_invalid",
                            false,
                            FailureReason::PathInvalid,
                            record.retry_count,
                        )
                        .await;
                    let _ = error;
                    continue;
                }
            };

            let target_state = match record.state {
                DownloadState::Paused => DownloadState::Paused,
                DownloadState::WaitingForUser => DownloadState::WaitingForUser,
                DownloadState::Queued
                | DownloadState::Preparing
                | DownloadState::Downloading
                | DownloadState::Verifying
                | DownloadState::Staged
                | DownloadState::Committing
                | DownloadState::RetryWait
                | DownloadState::Recovering => DownloadState::Queued,
                DownloadState::Completed | DownloadState::Cancelled | DownloadState::Failed => {
                    continue;
                }
            };

            let (reconciled_bytes, keep_validators) = match part_len {
                None | Some(0) => {
                    let _ = self.0.paths.remove_download_part(record.id);
                    (0, false)
                }
                Some(len) => {
                    if let Some(expected_total) = record.total_bytes
                        && len > expected_total
                    {
                        let _ = self.0.paths.remove_download_part(record.id);
                        (0, false)
                    } else if len > self.0.config.max_artifact_bytes {
                        let _ = self.0.paths.remove_download_part(record.id);
                        (0, false)
                    } else {
                        let has_validator = record.supports_range
                            && (record.etag.as_deref().is_some_and(is_strong_etag)
                                || record.last_modified.is_some());
                        if !has_validator {
                            let _ = self.0.paths.remove_download_part(record.id);
                            (0, false)
                        } else {
                            (len, true)
                        }
                    }
                }
            };

            store
                .apply_recovery_state(record.id, target_state, reconciled_bytes, keep_validators)
                .await?;
            if target_state == DownloadState::Queued {
                recovered_runnable += 1;
            }
        }

        // Clean orphan .part files not referenced by any unfinished row.
        if let Ok(part_ids) = self.0.paths.list_download_part_ids() {
            for part_id in part_ids {
                if !active_ids.contains(&part_id) {
                    let _ = self.0.paths.remove_download_part(part_id);
                }
            }
        }

        if resume_queue && recovered_runnable > 0 {
            self.ensure_runner_started()?;
        }

        Ok(recovered_runnable)
    }

    pub(crate) async fn enqueue(
        &self,
        request: DownloadRequest,
    ) -> Result<EnqueueOutcome, AppError> {
        self.enqueue_internal(request, false).await
    }

    pub(crate) async fn enqueue_pinned(
        &self,
        request: DownloadRequest,
    ) -> Result<EnqueueOutcome, AppError> {
        self.enqueue_internal(request, true).await
    }

    async fn enqueue_internal(
        &self,
        request: DownloadRequest,
        pin_on_complete: bool,
    ) -> Result<EnqueueOutcome, AppError> {
        if self.0.shutdown.is_cancelled() {
            return Err(AppError::new(ErrorCode::JobUnavailable, "enqueue_download"));
        }
        let validated = validate_download_request(request, &self.0.config.url_policy)?;
        let _control = self.0.queue_control.lock().await;
        let store = self.0.storage.downloads();

        // Check active queue deduplication first.
        if let Some(existing) = store.find_active_by_dedup_key(&validated.dedup_key).await? {
            if self
                .0
                .runtime
                .lock()
                .unwrap()
                .items
                .get(&existing.id)
                .is_some_and(|control| control.cancel.is_cancelled())
            {
                return Err(AppError::new(
                    ErrorCode::DownloadInvalidState,
                    "enqueue_download",
                ));
            }
            let waiter_id = self.register_waiter_with_pin(existing.id, pin_on_complete);
            if pin_on_complete
                && let Some(outcome) = self
                    .reconcile_late_pin_after_register(&store, existing.id, waiter_id)
                    .await?
            {
                return Ok(outcome);
            }
            let item = self.emit_change(&existing, true).await;
            return Ok(EnqueueOutcome {
                item,
                waiter_id: Some(waiter_id),
                deduplicated: true,
                cache_hit: false,
            });
        }

        // Check verified cache hit before hitting HTTP (holding cache lock across DB commit).
        if validated.expected_hashes.has_any()
            && let Some((cache_entry, cache_lock)) = self
                .find_and_verify_cache_hit(
                    &store,
                    validated.expected_size,
                    &validated.expected_hashes,
                )
                .await?
        {
            if pin_on_complete {
                store.set_cache_pin(&cache_entry.sha256, 1).await?;
            }
            let recorded = store
                .record_cache_hit_completed(&validated, &cache_entry)
                .await?;
            if recorded.is_none() && pin_on_complete {
                let _ = store.set_cache_pin(&cache_entry.sha256, -1).await;
            }
            drop(cache_lock);
            self.prune_cache_lock(&cache_entry.sha256);
            if let Some(record) = recorded {
                let item = self.emit_change(&record, true).await;
                return Ok(EnqueueOutcome {
                    item,
                    waiter_id: None,
                    deduplicated: false,
                    cache_hit: true,
                });
            }
        }

        let (record, deduplicated) = store
            .enqueue_or_join(&validated, self.0.config.max_queue_items)
            .await?;
        let waiter_id = self.register_waiter_with_pin(record.id, pin_on_complete);
        if !deduplicated && let Err(err) = self.ensure_runner_started() {
            self.remove_waiter(record.id, waiter_id);
            let _ = store.delete_unstarted_queued(record.id).await;
            return Err(err);
        }
        if pin_on_complete
            && deduplicated
            && let Some(outcome) = self
                .reconcile_late_pin_after_register(&store, record.id, waiter_id)
                .await?
        {
            return Ok(outcome);
        }
        let item = self.emit_change(&record, true).await;
        Ok(EnqueueOutcome {
            item,
            waiter_id: Some(waiter_id),
            deduplicated,
            cache_hit: false,
        })
    }

    /// Reconciles the case where an active download transitioned to `Completed`
    /// after SQLite lookup but before `register_waiter_with_pin` ran.
    async fn reconcile_late_pin_after_register(
        &self,
        store: &DownloadStore,
        id: DownloadId,
        waiter_id: WaiterId,
    ) -> Result<Option<EnqueueOutcome>, AppError> {
        let latest = store.get(id).await?;
        if latest.state != DownloadState::Completed {
            return Ok(None);
        }
        // Wait briefly if `attempt_once` is currently inside its commit transaction.
        while self
            .0
            .runtime
            .lock()
            .unwrap()
            .pin_pending_commit
            .contains(&id)
        {
            tokio::task::yield_now().await;
        }
        let still_unapplied = self
            .0
            .runtime
            .lock()
            .unwrap()
            .take_pending_pin(id, waiter_id);
        if still_unapplied {
            let sha256 = latest
                .artifact_sha256
                .as_deref()
                .ok_or_else(|| AppError::new(ErrorCode::DownloadStorageFailed, "pin_download"))?;
            let _lock = self.acquire_cache_lock(sha256).await;
            if let Err(error) = store.set_cache_pin(sha256, 1).await {
                self.remove_waiter(id, waiter_id);
                return Err(error);
            }
            self.remove_waiter(id, waiter_id);
        } else {
            self.consume_waiter(id, waiter_id, true)?;
        }
        let item = self.build_view(&latest);
        Ok(Some(EnqueueOutcome {
            item,
            waiter_id: None,
            deduplicated: true,
            cache_hit: false,
        }))
    }

    /// Waits for a specific download using an independent `WaiterId`.
    /// Cancelling this waiter only aborts this caller's wait without cancelling
    /// other consumers or the download itself.
    pub(crate) async fn wait_for_download(
        &self,
        id: DownloadId,
        waiter_id: WaiterId,
    ) -> Result<DownloadItemView, AppError> {
        let rx = {
            let runtime = self.0.runtime.lock().unwrap();
            runtime
                .waiters
                .get(&id)
                .and_then(|map| map.get(&waiter_id))
                .map(|waiter| waiter.signal.subscribe())
        };
        let Some(mut receiver) = rx else {
            return Err(AppError::new(ErrorCode::ProviderCancelled, "wait_download"));
        };

        let store = self.0.storage.downloads();
        loop {
            let signal = *receiver.borrow_and_update();
            if signal == WaiterSignal::WaiterCancelled {
                return Err(AppError::new(ErrorCode::ProviderCancelled, "wait_download"));
            }
            let current = match store.get(id).await {
                Ok(record) => record,
                Err(error) => {
                    self.cancel_pinned_waiter_and_unpin(id, waiter_id).await;
                    return Err(error);
                }
            };
            let commit_pending = self
                .0
                .runtime
                .lock()
                .unwrap()
                .pin_pending_commit
                .contains(&id);
            if !commit_pending
                && (current.state.is_terminal() || current.state == DownloadState::WaitingForUser)
            {
                let view = self.build_view(&current);
                self.consume_waiter(id, waiter_id, current.state == DownloadState::Completed)?;
                return Ok(view);
            }
            if signal == WaiterSignal::Finished {
                self.remove_waiter(id, waiter_id);
                return Err(AppError::new(
                    ErrorCode::DownloadStorageFailed,
                    "wait_download",
                ));
            }
            if receiver.changed().await.is_err() {
                return Err(AppError::new(ErrorCode::ProviderCancelled, "wait_download"));
            }
        }
    }

    pub(crate) fn cancel_waiter(&self, id: DownloadId, waiter_id: WaiterId) -> bool {
        self.cancel_waiter_inner(id, waiter_id)
    }

    /// Cancels a waiter registered via `enqueue_pinned` and safely removes any
    /// pin that raced with completion so no `pin_count` leak occurs.
    pub(crate) async fn cancel_pinned_waiter_and_unpin(&self, id: DownloadId, waiter_id: WaiterId) {
        self.cancel_waiter_inner(id, waiter_id);
        while self
            .0
            .runtime
            .lock()
            .unwrap()
            .pin_pending_commit
            .contains(&id)
        {
            tokio::task::yield_now().await;
        }
        let owned = self
            .0
            .runtime
            .lock()
            .unwrap()
            .take_committed_pin(id, waiter_id);
        if owned
            && let Ok(latest) = self.0.storage.downloads().get(id).await
            && latest.state == DownloadState::Completed
            && let Some(ref sha256) = latest.artifact_sha256
        {
            let _ = self.set_cache_pin(sha256, -1).await;
        }
    }

    fn cancel_waiter_inner(&self, id: DownloadId, waiter_id: WaiterId) -> bool {
        let mut runtime = self.0.runtime.lock().unwrap();
        runtime.take_pending_pin(id, waiter_id);
        if let Some(waiter) = runtime.take_waiter(id, waiter_id) {
            waiter.signal.send_replace(WaiterSignal::WaiterCancelled);
            return true;
        }
        false
    }

    pub(crate) async fn get(&self, id: DownloadId) -> Result<DownloadItemView, AppError> {
        let record = self.0.storage.downloads().get(id).await?;
        Ok(self.build_view(&record))
    }

    pub(crate) async fn snapshot(&self) -> Result<DownloadQueueSnapshot, AppError> {
        let records = self.0.storage.downloads().list_activity().await?;
        let items: Vec<DownloadItemView> = records.iter().map(|r| self.build_view(r)).collect();
        let summary = summarize_views(&items);
        let sequence = self.0.sequence.load(Ordering::Acquire);
        Ok(DownloadQueueSnapshot {
            sequence,
            summary,
            items,
        })
    }

    pub(crate) async fn control_from_activity(
        &self,
        id: DownloadId,
        action: DownloadAction,
    ) -> Result<(), AppError> {
        let _control = self.0.queue_control.lock().await;
        let view = self.get(id).await?;
        let invalid = || AppError::new(ErrorCode::DownloadInvalidState, "control_download");
        if !view.available_actions.contains(&action) {
            return Err(invalid());
        }
        match action {
            DownloadAction::Pause => {
                let item = self.pause(id).await?;
                if item.state != DownloadState::Paused {
                    return Err(invalid());
                }
                Ok(())
            }
            DownloadAction::Resume => self.resume(id).await.map(drop),
            DownloadAction::Cancel => {
                let item = self.cancel(id).await?;
                if item.state != DownloadState::Cancelled {
                    return Err(invalid());
                }
                Ok(())
            }
            DownloadAction::Retry => {
                let busy = {
                    let runtime = self.0.runtime.lock().unwrap();
                    runtime.items.contains_key(&id) || runtime.waiters.contains_key(&id)
                };
                if busy {
                    return Err(invalid());
                }
                let (_, waiter) = self.retry(id).await?;
                self.remove_waiter(id, waiter);
                Ok(())
            }
            DownloadAction::RemoveFromHistory | DownloadAction::OpenOfficialPage => Err(invalid()),
        }
    }

    pub(crate) fn active_runner_id(&self) -> Option<JobId> {
        self.0.runtime.lock().unwrap().runner_job_id
    }

    pub(crate) async fn pause(&self, id: DownloadId) -> Result<DownloadItemView, AppError> {
        let store = self.0.storage.downloads();
        let current = store.get(id).await?;
        match current.state {
            DownloadState::Paused => Ok(self.build_view(&current)),
            DownloadState::Queued => {
                let updated = store.transition_state(id, DownloadState::Paused).await?;
                Ok(self.emit_change(&updated, true).await)
            }
            DownloadState::Preparing | DownloadState::Downloading | DownloadState::RetryWait => {
                let accepted = self
                    .0
                    .runtime
                    .lock()
                    .unwrap()
                    .items
                    .get(&id)
                    .is_some_and(|ctrl| {
                        if ctrl.pause_closed {
                            return false;
                        }
                        ctrl.pause.cancel();
                        true
                    });
                if !accepted {
                    return Err(AppError::new(
                        ErrorCode::DownloadInvalidState,
                        "pause_download",
                    ));
                }
                // Wait briefly for in-flight task to flush and persist Paused state.
                for _ in 0..40 {
                    let latest = store.get(id).await?;
                    if latest.state == DownloadState::Paused || latest.state.is_terminal() {
                        return Ok(self.build_view(&latest));
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                let latest = store.get(id).await?;
                Ok(self.build_view(&latest))
            }
            _ => Err(AppError::new(
                ErrorCode::DownloadInvalidState,
                "pause_download",
            )),
        }
    }

    pub(crate) async fn resume(&self, id: DownloadId) -> Result<DownloadItemView, AppError> {
        let store = self.0.storage.downloads();
        let current = store.get(id).await?;
        if current.state != DownloadState::Paused {
            return Err(AppError::new(
                ErrorCode::DownloadInvalidState,
                "resume_download",
            ));
        }
        // Paused is persisted before the worker releases its runtime control.
        // Wait for that worker before another claim can reuse this ID.
        let stopped = tokio::time::timeout(Duration::from_secs(2), async {
            while self.0.runtime.lock().unwrap().items.contains_key(&id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        if stopped.is_err() {
            return Err(AppError::new(
                ErrorCode::DownloadInvalidState,
                "resume_download",
            ));
        }
        let updated = store.transition_state(id, DownloadState::Queued).await?;
        if let Err(err) = self.ensure_runner_started() {
            let _ = store.transition_state(id, DownloadState::Paused).await;
            return Err(err);
        }
        let view = self.emit_change(&updated, true).await;
        Ok(view)
    }

    pub(crate) async fn cancel(&self, id: DownloadId) -> Result<DownloadItemView, AppError> {
        let store = self.0.storage.downloads();
        let current = store.get(id).await?;
        match current.state {
            DownloadState::Cancelled => Ok(self.build_view(&current)),
            DownloadState::Completed | DownloadState::Failed | DownloadState::Committing => Err(
                AppError::new(ErrorCode::DownloadInvalidState, "cancel_download"),
            ),
            DownloadState::Queued | DownloadState::Paused | DownloadState::WaitingForUser => {
                let updated = store.mark_cancelled(id).await?;
                let _ = self.0.paths.remove_download_part(id);
                let view = self.emit_change(&updated, true).await;
                self.notify_waiters_finished(id);
                Ok(view)
            }
            DownloadState::Preparing
            | DownloadState::Downloading
            | DownloadState::Verifying
            | DownloadState::Staged
            | DownloadState::RetryWait
            | DownloadState::Recovering => {
                let accepted = self
                    .0
                    .runtime
                    .lock()
                    .unwrap()
                    .items
                    .get(&id)
                    .is_some_and(|ctrl| {
                        if ctrl.cancel_closed {
                            return false;
                        }
                        ctrl.cancel.cancel();
                        true
                    });
                if !accepted {
                    return Err(AppError::new(
                        ErrorCode::DownloadInvalidState,
                        "cancel_download",
                    ));
                }
                for _ in 0..80 {
                    let latest = store.get(id).await?;
                    if latest.state.is_terminal() {
                        return Ok(self.build_view(&latest));
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                let latest = store.get(id).await?;
                Ok(self.build_view(&latest))
            }
        }
    }

    pub(crate) async fn retry(
        &self,
        id: DownloadId,
    ) -> Result<(DownloadItemView, WaiterId), AppError> {
        let store = self.0.storage.downloads();
        let previous = store.get(id).await?;
        let updated = store
            .retry_terminal(id, self.0.config.max_queue_items)
            .await?;
        let waiter_id = self.register_waiter_with_pin(id, false);
        if let Err(err) = self.ensure_runner_started() {
            self.remove_waiter(id, waiter_id);
            let _ = store.restore_terminal_state(id, &previous).await;
            return Err(err);
        }
        let view = self.emit_change(&updated, true).await;
        Ok((view, waiter_id))
    }

    pub(crate) async fn read_verified_cached_artifact(
        &self,
        sha256: &str,
        expected: &ExpectedHashes,
        expected_size: Option<u64>,
    ) -> Result<Option<std::fs::File>, AppError> {
        let store = self.0.storage.downloads();
        let _lock = self.acquire_cache_lock(sha256).await;
        let Some(cache_entry) = store.find_cache_candidate(Some(sha256), None, None).await? else {
            return Ok(None);
        };
        if self
            .verify_cached_record_on_disk(&store, &cache_entry, expected_size, expected)
            .await?
        {
            return self.0.paths.open_cached_artifact_for_read(sha256);
        }
        Ok(None)
    }

    pub(crate) async fn set_cache_pin(&self, sha256: &str, delta: i64) -> Result<(), AppError> {
        self.0
            .storage
            .downloads()
            .set_cache_pin(sha256, delta)
            .await
    }

    pub(crate) async fn cleanup_aborted_install_downloads(
        &self,
        download_ids: &[DownloadId],
        parent_job_id: Option<JobId>,
    ) -> Result<(), AppError> {
        let store = self.0.storage.downloads();
        let cancelled = store
            .cancel_downloads_for_aborted_install(download_ids, parent_job_id)
            .await?;
        for dl_id in cancelled {
            let _ = self.0.paths.remove_download_part(dl_id);
            if let Ok(record) = store.get(dl_id).await {
                let _ = self.emit_change(&record, true).await;
            }
        }
        Ok(())
    }

    pub(crate) async fn reconcile_cache_pins_and_evict(
        &self,
        active_pinned_sha256s: &[String],
    ) -> Result<usize, AppError> {
        let store = self.0.storage.downloads();
        let cleared = store
            .reconcile_unpinned_cache(active_pinned_sha256s)
            .await?;
        if cleared > 0 {
            let _ = self.evict_cache_if_needed().await;
        }
        Ok(cleared)
    }

    pub(crate) async fn resume_recovered_queue(&self) -> Result<(), AppError> {
        let store = self.0.storage.downloads();
        let unfinished = store.list_unfinished_for_recovery().await?;
        if unfinished.iter().any(|r| r.state == DownloadState::Queued) {
            self.ensure_runner_started()?;
        }
        Ok(())
    }

    pub(crate) async fn evict_cache_if_needed(&self) -> Result<usize, AppError> {
        let store = self.0.storage.downloads();
        let mut total = store.total_cache_bytes().await?;
        if total <= self.0.config.max_cache_bytes {
            return Ok(0);
        }
        let entries = store.list_cache_lru().await?;
        let mut evicted = 0usize;
        for entry in entries {
            if total <= self.0.config.max_cache_bytes {
                break;
            }
            if entry.pin_count > 0 {
                continue;
            }
            let lock = self.acquire_cache_lock(&entry.sha256).await;
            let paths = self.0.paths.clone();
            let sha = entry.sha256.clone();
            let remove_res =
                tokio::task::spawn_blocking(move || paths.remove_cached_artifact(&sha))
                    .await
                    .unwrap_or_else(|_| {
                        Err(AppError::new(ErrorCode::DownloadStorageFailed, "evict"))
                    });
            if remove_res.is_ok() {
                store.remove_cache_entry(&entry.sha256).await?;
                total = total.saturating_sub(entry.size_bytes);
                evicted += 1;
            }
            drop(lock);
            self.prune_cache_lock(&entry.sha256);
        }
        Ok(evicted)
    }

    fn ensure_runner_started(&self) -> Result<(), AppError> {
        if self.0.shutdown.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::JobUnavailable,
                "start_download_queue",
            ));
        }
        let mut runtime = self.0.runtime.lock().unwrap();
        self.0.runner_dirty.store(true, Ordering::Release);
        if runtime.runner_active {
            self.0.runner_notify.notify_one();
            return Ok(());
        }
        let manager = self.clone();
        let job_id = self
            .0
            .jobs
            .start(move |job| async move { manager.run_queue_loop(job).await })?;
        runtime.runner_active = true;
        runtime.runner_job_id = Some(job_id);
        Ok(())
    }

    async fn run_queue_loop(self, job: JobContext) -> Result<JobOutcome, AppError> {
        let tracker = TaskTracker::new();
        let store = self.0.storage.downloads();
        let job_cancel = job.child_cancellation_token();
        let mut idle_ticks = 0u8;

        loop {
            if self.0.shutdown.is_cancelled() || job_cancel.is_cancelled() {
                break;
            }
            self.0.runner_dirty.store(false, Ordering::Release);

            let mut spawned_any = false;

            // Claim artifact pool first (higher priority than icons).
            while let Ok(permit) = Arc::clone(&self.0.artifact_permits).try_acquire_owned() {
                let _control = self.0.queue_control.lock().await;
                match store.claim_next_queued(DownloadPool::Artifact).await {
                    Ok(Some(record)) => {
                        spawned_any = true;
                        self.spawn_download_task(&tracker, record, permit, job_cancel.clone());
                    }
                    Ok(None) => {
                        drop(permit);
                        break;
                    }
                    Err(_) => {
                        drop(permit);
                        break;
                    }
                }
            }

            // Claim icon pool separately (never blocks artifact slots).
            while let Ok(permit) = Arc::clone(&self.0.icon_permits).try_acquire_owned() {
                let _control = self.0.queue_control.lock().await;
                match store.claim_next_queued(DownloadPool::Icon).await {
                    Ok(Some(record)) => {
                        spawned_any = true;
                        self.spawn_download_task(&tracker, record, permit, job_cancel.clone());
                    }
                    Ok(None) => {
                        drop(permit);
                        break;
                    }
                    Err(_) => {
                        drop(permit);
                        break;
                    }
                }
            }

            self.report_aggregate_job_progress(&job).await;

            let (has_queued, has_active) = store
                .has_runnable_or_active()
                .await
                .unwrap_or((false, false));
            if !spawned_any && !has_queued && !has_active && tracker.is_empty() {
                idle_ticks += 1;
                if idle_ticks >= 2 {
                    let should_exit = {
                        let mut runtime = self.0.runtime.lock().unwrap();
                        if self.0.runner_dirty.swap(false, Ordering::AcqRel) {
                            false
                        } else {
                            runtime.runner_active = false;
                            runtime.runner_job_id = None;
                            true
                        }
                    };
                    if should_exit {
                        break;
                    }
                    idle_ticks = 0;
                    continue;
                }
            } else {
                idle_ticks = 0;
            }

            let wake = self.0.runner_notify.notified();
            let _ = self
                .run_interruptible(
                    &CancellationToken::new(),
                    &CancellationToken::new(),
                    &job_cancel,
                    async {
                        let _ = tokio::time::timeout(Duration::from_millis(80), wake).await;
                    },
                )
                .await;
        }

        // Wait for all active download workers to flush/cancel cleanly before exiting JobManager task.
        tracker.close();
        tracker.wait().await;

        {
            let mut runtime = self.0.runtime.lock().unwrap();
            runtime.runner_active = false;
            runtime.runner_job_id = None;
        }

        if job_cancel.is_cancelled() && !self.0.shutdown.is_cancelled() {
            Ok(JobOutcome::Cancelled)
        } else {
            Ok(JobOutcome::Completed)
        }
    }

    fn spawn_download_task(
        &self,
        tracker: &TaskTracker,
        record: DownloadRecord,
        permit: tokio::sync::OwnedSemaphorePermit,
        job_cancel: CancellationToken,
    ) {
        let manager = self.clone();
        let pause = CancellationToken::new();
        let cancel = CancellationToken::new();
        {
            let mut runtime = self.0.runtime.lock().unwrap();
            let ctrl = runtime
                .items
                .entry(record.id)
                .or_insert_with(ItemControl::new);
            ctrl.pause = pause.clone();
            ctrl.cancel = cancel.clone();
            ctrl.pause_closed = false;
            ctrl.cancel_closed = false;
        }
        tracker.spawn(async move {
            let _permit = permit;
            manager
                .execute_download(record, pause, cancel, job_cancel)
                .await;
            manager.0.runner_notify.notify_one();
        });
    }

    async fn execute_download(
        &self,
        mut record: DownloadRecord,
        pause: CancellationToken,
        cancel: CancellationToken,
        job_cancel: CancellationToken,
    ) {
        let store = self.0.storage.downloads();
        let _ = self.emit_change(&record, true).await;

        let mut retry_count = record.retry_count;

        loop {
            if let Some(kind) = self.current_interrupt(&pause, &cancel, &job_cancel) {
                self.handle_interruption(&store, record.id, kind).await;
                break;
            }

            // Re-read latest row before attempt.
            let Ok(latest) = store.get(record.id).await else {
                break;
            };
            record = latest;
            if record.state.is_terminal() || record.state == DownloadState::Paused {
                break;
            }

            match self
                .attempt_once(&store, &record, &pause, &cancel, &job_cancel)
                .await
            {
                AttemptOutcome::CompletedDownload => {
                    self.notify_waiters_finished(record.id);
                    break;
                }
                AttemptOutcome::Interrupted(kind) => {
                    self.handle_interruption(&store, record.id, kind).await;
                    break;
                }
                AttemptOutcome::PermanentFailure { code, reason } => {
                    let _ = self.0.paths.remove_download_part(record.id);
                    let _ = AppError::new(code, "download_artifact");
                    if let Ok(failed) = store
                        .mark_failed(
                            record.id,
                            code,
                            code.message_key(),
                            false,
                            reason,
                            retry_count,
                        )
                        .await
                    {
                        self.emit_change(&failed, true).await;
                    }
                    self.notify_waiters_finished(record.id);
                    break;
                }
                AttemptOutcome::Retryable {
                    code,
                    reason,
                    retry_after,
                } => {
                    let jitter_seed = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_nanos() as u64;
                    let Some(delay) = self.0.config.retry_policy.compute_delay(
                        retry_count,
                        retry_after,
                        jitter_seed,
                    ) else {
                        let _ = AppError::new(code, "download_artifact");
                        if let Ok(failed) = store
                            .mark_failed(
                                record.id,
                                code,
                                code.message_key(),
                                true,
                                reason,
                                retry_count,
                            )
                            .await
                        {
                            self.emit_change(&failed, true).await;
                        }
                        self.notify_waiters_finished(record.id);
                        break;
                    };

                    retry_count += 1;
                    if let Ok(waiting) = store
                        .set_retry_wait(record.id, retry_count, None, reason)
                        .await
                    {
                        self.emit_change(&waiting, true).await;
                    }

                    match self
                        .run_interruptible(&pause, &cancel, &job_cancel, tokio::time::sleep(delay))
                        .await
                    {
                        Ok(()) => {
                            if let Ok(preparing) = store
                                .transition_state(record.id, DownloadState::Preparing)
                                .await
                            {
                                self.emit_change(&preparing, true).await;
                            }
                        }
                        Err(kind) => {
                            self.handle_interruption(&store, record.id, kind).await;
                            break;
                        }
                    }
                }
            }
        }

        self.0.runtime.lock().unwrap().items.remove(&record.id);
    }

    async fn handle_interruption(
        &self,
        store: &DownloadStore,
        id: DownloadId,
        kind: InterruptKind,
    ) {
        match kind {
            InterruptKind::Shutdown => {
                // Preserve .part progress and re-queue for next startup recovery.
                let part_len = self
                    .0
                    .paths
                    .stat_download_part(id)
                    .ok()
                    .flatten()
                    .unwrap_or(0);
                if let Ok(rec) = store.get(id).await {
                    let keep = rec.supports_range
                        && (rec.etag.as_deref().is_some_and(is_strong_etag)
                            || rec.last_modified.is_some());
                    let _ = store
                        .apply_recovery_state(id, DownloadState::Queued, part_len, keep)
                        .await;
                    if let Ok(updated) = store.get(id).await {
                        self.emit_change(&updated, true).await;
                    }
                }
            }
            InterruptKind::Paused => {
                if let Ok(updated) = store.transition_state(id, DownloadState::Paused).await {
                    self.emit_change(&updated, true).await;
                }
            }
            InterruptKind::Cancelled => {
                let _ = self.0.paths.remove_download_part(id);
                if let Ok(updated) = store.mark_cancelled(id).await {
                    self.emit_change(&updated, true).await;
                }
                self.notify_waiters_finished(id);
            }
        }
    }

    async fn run_interruptible<T>(
        &self,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
        fut: impl Future<Output = T>,
    ) -> Result<T, InterruptKind> {
        if let Some(kind) = self.current_interrupt(pause, cancel, job_cancel) {
            return Err(kind);
        }
        let res = self
            .0
            .shutdown
            .run_until_cancelled(cancel.run_until_cancelled(
                job_cancel.run_until_cancelled(pause.run_until_cancelled(fut)),
            ))
            .await;
        if let Some(kind) = self.current_interrupt(pause, cancel, job_cancel) {
            return Err(kind);
        }
        match res {
            None => Err(InterruptKind::Shutdown),
            Some(None) => Err(InterruptKind::Cancelled),
            Some(Some(None)) => Err(InterruptKind::Cancelled),
            Some(Some(Some(None))) => Err(InterruptKind::Paused),
            Some(Some(Some(Some(val)))) => Ok(val),
        }
    }

    fn current_interrupt(
        &self,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> Option<InterruptKind> {
        if self.0.shutdown.is_cancelled() {
            Some(InterruptKind::Shutdown)
        } else if cancel.is_cancelled() || job_cancel.is_cancelled() {
            Some(InterruptKind::Cancelled)
        } else if pause.is_cancelled() {
            Some(InterruptKind::Paused)
        } else {
            None
        }
    }

    async fn attempt_once(
        &self,
        store: &DownloadStore,
        record: &DownloadRecord,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> AttemptOutcome {
        let id = record.id;

        if let Some(expected_size) = record.expected_size
            && expected_size > self.0.config.max_artifact_bytes
        {
            return AttemptOutcome::PermanentFailure {
                code: ErrorCode::LocalLimitExceeded,
                reason: FailureReason::ResourceLimitExceeded,
            };
        }

        // Check existing .part file on disk.
        let existing_part_len = match self.0.paths.stat_download_part(id) {
            Ok(len) => len.unwrap_or(0),
            Err(error) => {
                let _ = error;
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::PathInvalid,
                    reason: FailureReason::PathInvalid,
                };
            }
        };

        let expected_hashes = ExpectedHashes {
            sha256: record.expected_sha256.clone(),
            sha1: record.expected_sha1.clone(),
            sha512: record.expected_sha512.clone(),
        };

        // Handle already-complete .part on disk before touching network.
        if existing_part_len > 0
            && let Some(expected_size) = record.expected_size
        {
            if existing_part_len == expected_size {
                if let Some(kind) = self.close_actions(id, false, pause, cancel, job_cancel) {
                    return AttemptOutcome::Interrupted(kind);
                }
                if let Ok(v) = store.transition_state(id, DownloadState::Verifying).await {
                    self.emit_change(&v, true).await;
                }
                match self
                    .verify_part_on_disk(id, Some(expected_size), &expected_hashes)
                    .await
                {
                    Ok(verified) => {
                        return self
                            .stage_and_commit(store, record, verified, pause, cancel, job_cancel)
                            .await;
                    }
                    Err(_) => {
                        let _ = self.0.paths.remove_download_part(id);
                        let _ = store.reset_partial_metadata(id).await;
                        if store
                            .transition_state(id, DownloadState::Preparing)
                            .await
                            .is_err()
                        {
                            return AttemptOutcome::PermanentFailure {
                                code: ErrorCode::DownloadInvalidState,
                                reason: FailureReason::Internal,
                            };
                        }
                        if let Some(control) = self.0.runtime.lock().unwrap().items.get_mut(&id) {
                            control.pause_closed = false;
                        }
                    }
                }
            } else if existing_part_len > expected_size {
                let _ = self.0.paths.remove_download_part(id);
                let _ = store.reset_partial_metadata(id).await;
            }
        }

        let current_part_len = self
            .0
            .paths
            .stat_download_part(id)
            .ok()
            .flatten()
            .unwrap_or(0);
        let can_resume = current_part_len > 0
            && record.supports_range
            && (record.etag.as_deref().is_some_and(is_strong_etag)
                || record.last_modified.is_some());

        let resume_offset = if can_resume {
            current_part_len
        } else {
            if current_part_len > 0 {
                let _ = self.0.paths.remove_download_part(id);
                let _ = store.reset_partial_metadata(id).await;
            }
            0
        };

        // Pre-flight disk space check.
        if let Some(expected_size) = record.expected_size {
            let needed = expected_size
                .saturating_sub(resume_offset)
                .saturating_add(self.0.config.min_free_disk_margin);
            match self.0.disk_checker.available_bytes(&self.0.paths) {
                Ok(avail) if avail < needed => {
                    return AttemptOutcome::PermanentFailure {
                        code: ErrorCode::DiskFull,
                        reason: FailureReason::DiskFull,
                    };
                }
                Ok(_) => {}
                Err(_) => {
                    return AttemptOutcome::PermanentFailure {
                        code: ErrorCode::DownloadStorageFailed,
                        reason: FailureReason::Internal,
                    };
                }
            }
        }

        let initial_url = match self
            .0
            .config
            .url_policy
            .validate_initial_url(record.source, &record.target_url)
        {
            Ok(url) => url,
            Err((code, reason)) => return AttemptOutcome::PermanentFailure { code, reason },
        };

        // Execute HTTP GET with manual validated redirects (never forwards secrets!).
        let response = match self
            .send_with_redirects(
                record.source,
                initial_url,
                resume_offset,
                record.etag.as_deref(),
                record.last_modified.as_deref(),
                pause,
                cancel,
                job_cancel,
            )
            .await
        {
            Ok(resp) => resp,
            Err(outcome) => return outcome,
        };

        let status = response.status();
        let headers = response.headers().clone();

        match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => {
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::ProviderNotFound,
                    reason: FailureReason::NotFound,
                };
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::ProviderAccessDenied,
                    reason: FailureReason::AccessDenied,
                };
            }
            StatusCode::BAD_REQUEST => {
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::ProviderInvalidResponse,
                    reason: FailureReason::Internal,
                };
            }
            StatusCode::TOO_MANY_REQUESTS => {
                return AttemptOutcome::Retryable {
                    code: ErrorCode::ProviderRateLimited,
                    reason: FailureReason::RateLimited,
                    retry_after: parse_retry_after(&headers),
                };
            }
            s if s.is_server_error() => {
                return AttemptOutcome::Retryable {
                    code: ErrorCode::ProviderUnavailable,
                    reason: FailureReason::NetworkError,
                    retry_after: parse_retry_after(&headers),
                };
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let _ = self.0.paths.remove_download_part(id);
                let _ = store.reset_partial_metadata(id).await;
                return AttemptOutcome::Retryable {
                    code: ErrorCode::ProviderUnavailable,
                    reason: FailureReason::RangeUnsupported,
                    retry_after: None,
                };
            }
            StatusCode::PARTIAL_CONTENT if resume_offset > 0 => {}
            StatusCode::OK => {}
            _ => {
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::ProviderInvalidResponse,
                    reason: FailureReason::Internal,
                };
            }
        }

        let resp_etag = headers
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|v| is_strong_etag(v))
            .map(str::to_owned);
        let resp_lm = headers
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(sanitize_last_modified);
        let resp_cl = headers
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let accept_ranges_bytes = headers
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));

        let (start_offset, expected_body_len, total_len, active_etag, active_lm, supports_range) =
            if status == StatusCode::PARTIAL_CONTENT {
                let cr = headers
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok());
                match validate_partial_response(
                    resume_offset,
                    record.etag.as_deref(),
                    record.last_modified.as_deref(),
                    record.total_bytes,
                    headers
                        .get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok()),
                    resp_lm.as_deref(),
                    cr,
                    resp_cl,
                ) {
                    PartialCheckOutcome::Append {
                        expected_body_len,
                        total_len,
                    } => {
                        let etag = resp_etag.or_else(|| record.etag.clone());
                        let lm = resp_lm.or_else(|| record.last_modified.clone());
                        (
                            resume_offset,
                            Some(expected_body_len),
                            total_len,
                            etag,
                            lm,
                            true,
                        )
                    }
                    PartialCheckOutcome::RestartFromZero => {
                        let _ = self.0.paths.remove_download_part(id);
                        let _ = store.reset_partial_metadata(id).await;
                        return AttemptOutcome::Retryable {
                            code: ErrorCode::ProviderUnavailable,
                            reason: FailureReason::RepresentationChanged,
                            retry_after: None,
                        };
                    }
                }
            } else {
                // Status 200 OK: never merge with prior .part bytes!
                if let (Some(expected_size), Some(cl)) = (record.expected_size, resp_cl)
                    && expected_size != cl
                {
                    return AttemptOutcome::PermanentFailure {
                        code: ErrorCode::HashMismatch,
                        reason: FailureReason::SizeMismatch,
                    };
                }
                if let Some(cl) = resp_cl {
                    if cl > self.0.config.max_artifact_bytes {
                        return AttemptOutcome::PermanentFailure {
                            code: ErrorCode::LocalLimitExceeded,
                            reason: FailureReason::ResourceLimitExceeded,
                        };
                    }
                    let needed = cl.saturating_add(self.0.config.min_free_disk_margin);
                    if let Ok(avail) = self.0.disk_checker.available_bytes(&self.0.paths)
                        && avail < needed
                    {
                        return AttemptOutcome::PermanentFailure {
                            code: ErrorCode::DiskFull,
                            reason: FailureReason::DiskFull,
                        };
                    }
                }
                let _ = self.0.paths.remove_download_part(id);
                let supports_range =
                    accept_ranges_bytes && (resp_etag.is_some() || resp_lm.is_some());
                (
                    0,
                    resp_cl,
                    record.expected_size.or(resp_cl),
                    resp_etag,
                    resp_lm,
                    supports_range,
                )
            };

        let _ = store
            .update_http_metadata_and_progress(
                id,
                start_offset,
                total_len,
                active_etag.as_deref(),
                active_lm.as_deref(),
                supports_range,
            )
            .await;

        match store.transition_state(id, DownloadState::Downloading).await {
            Ok(downloading) => {
                self.emit_change(&downloading, true).await;
            }
            Err(_) => {
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::DownloadInvalidState,
                    reason: FailureReason::Internal,
                };
            }
        }

        // Stream response chunks to blocking `.part` file writer (bounded memory!).
        let stream_res = self
            .stream_response_to_part(
                store,
                id,
                response,
                start_offset,
                expected_body_len,
                total_len,
                active_etag.as_deref(),
                active_lm.as_deref(),
                supports_range,
                pause,
                cancel,
                job_cancel,
            )
            .await;

        let written_total = match stream_res {
            Ok(written_total) => written_total,
            Err(outcome) => return outcome,
        };

        if let Some(expected_body) = expected_body_len {
            let received_this_attempt = written_total.saturating_sub(start_offset);
            if received_this_attempt != expected_body {
                return AttemptOutcome::Retryable {
                    code: ErrorCode::ProviderUnavailable,
                    reason: FailureReason::TruncatedResponse,
                    retry_after: None,
                };
            }
        }

        let _ = store
            .update_http_metadata_and_progress(
                id,
                written_total,
                total_len.or(Some(written_total)),
                active_etag.as_deref(),
                active_lm.as_deref(),
                supports_range,
            )
            .await;

        if let Some(kind) = self.close_actions(id, false, pause, cancel, job_cancel) {
            return AttemptOutcome::Interrupted(kind);
        }

        if let Ok(verifying) = store.transition_state(id, DownloadState::Verifying).await {
            self.emit_change(&verifying, true).await;
        }

        let verified = match self
            .verify_part_on_disk(id, record.expected_size.or(total_len), &expected_hashes)
            .await
        {
            Ok(v) => v,
            Err((code, reason)) => {
                return AttemptOutcome::PermanentFailure { code, reason };
            }
        };

        self.stage_and_commit(store, record, verified, pause, cancel, job_cancel)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_with_redirects(
        &self,
        source: DownloadSource,
        mut current_url: Url,
        resume_offset: u64,
        stored_etag: Option<&str>,
        stored_lm: Option<&str>,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> Result<reqwest::Response, AttemptOutcome> {
        for hop in 0..=self.0.config.url_policy.max_redirects {
            if let Some(kind) = self.current_interrupt(pause, cancel, job_cancel) {
                return Err(AttemptOutcome::Interrupted(kind));
            }

            // SSRF DNS check before connecting (skipped for loopback test mode).
            self.verify_network_target(&current_url, pause, cancel, job_cancel)
                .await?;

            let mut req = self.0.client.get(current_url.clone());
            if resume_offset > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={resume_offset}-"));
                if let Some(etag) = stored_etag.filter(|e| is_strong_etag(e)) {
                    req = req.header(reqwest::header::IF_RANGE, etag);
                } else if let Some(lm) = stored_lm {
                    req = req.header(reqwest::header::IF_RANGE, lm);
                }
            }

            let response = self
                .run_interruptible(pause, cancel, job_cancel, req.send())
                .await
                .map_err(AttemptOutcome::Interrupted)?;

            let response = match response {
                Ok(r) => r,
                Err(err) => {
                    let reason = if err.is_timeout() {
                        FailureReason::NetworkTimeout
                    } else {
                        FailureReason::NetworkError
                    };
                    return Err(AttemptOutcome::Retryable {
                        code: ErrorCode::ProviderUnavailable,
                        reason,
                        retry_after: None,
                    });
                }
            };

            if !self.0.config.url_policy.allow_loopback_http
                && let Some(remote) = response.remote_addr()
                && !is_public_ip(remote.ip())
            {
                return Err(AttemptOutcome::PermanentFailure {
                    code: ErrorCode::FileRestricted,
                    reason: FailureReason::UntrustedUrl,
                });
            }

            let status = response.status();
            if status.is_redirection() {
                if hop >= self.0.config.url_policy.max_redirects {
                    return Err(AttemptOutcome::PermanentFailure {
                        code: ErrorCode::InvalidRequest,
                        reason: FailureReason::InvalidRedirect,
                    });
                }
                let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    return Err(AttemptOutcome::PermanentFailure {
                        code: ErrorCode::InvalidRequest,
                        reason: FailureReason::InvalidRedirect,
                    });
                };
                current_url = self
                    .0
                    .config
                    .url_policy
                    .validate_redirect_url(source, &current_url, location)
                    .map_err(|(code, reason)| AttemptOutcome::PermanentFailure { code, reason })?;
                continue;
            }

            return Ok(response);
        }

        Err(AttemptOutcome::PermanentFailure {
            code: ErrorCode::InvalidRequest,
            reason: FailureReason::InvalidRedirect,
        })
    }

    async fn verify_network_target(
        &self,
        url: &Url,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> Result<(), AttemptOutcome> {
        if self.0.config.url_policy.allow_loopback_http {
            return Ok(());
        }
        let Some(host) = url.host_str() else {
            return Err(AttemptOutcome::PermanentFailure {
                code: ErrorCode::InvalidRequest,
                reason: FailureReason::UntrustedUrl,
            });
        };
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            if !is_public_ip(ip) {
                return Err(AttemptOutcome::PermanentFailure {
                    code: ErrorCode::FileRestricted,
                    reason: FailureReason::UntrustedUrl,
                });
            }
            return Ok(());
        }
        let host_owned = host.to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        let lookup = self
            .run_interruptible(
                pause,
                cancel,
                job_cancel,
                tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio::task::spawn_blocking(move || {
                        (host_owned.as_str(), port).to_socket_addrs()
                    }),
                ),
            )
            .await
            .map_err(AttemptOutcome::Interrupted)?
            .map_err(|_| AttemptOutcome::Retryable {
                code: ErrorCode::ProviderUnavailable,
                reason: FailureReason::NetworkTimeout,
                retry_after: None,
            })?
            .map_err(|_| AttemptOutcome::Retryable {
                code: ErrorCode::ProviderUnavailable,
                reason: FailureReason::NetworkError,
                retry_after: None,
            })?
            .map_err(|_| AttemptOutcome::Retryable {
                code: ErrorCode::ProviderUnavailable,
                reason: FailureReason::NetworkError,
                retry_after: None,
            })?;
        for addr in lookup {
            if !is_public_ip(addr.ip()) {
                return Err(AttemptOutcome::PermanentFailure {
                    code: ErrorCode::FileRestricted,
                    reason: FailureReason::UntrustedUrl,
                });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_response_to_part(
        &self,
        store: &DownloadStore,
        id: DownloadId,
        mut response: reqwest::Response,
        start_offset: u64,
        expected_body_len: Option<u64>,
        total_len: Option<u64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        supports_range: bool,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> Result<u64, AttemptOutcome> {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
        let paths = self.0.paths.clone();
        let truncate = start_offset == 0;

        let writer_handle =
            tokio::task::spawn_blocking(move || -> Result<(), (ErrorCode, FailureReason)> {
                let (file, file_len) =
                    paths
                        .open_download_part_for_write(id, truncate)
                        .map_err(|e| {
                            let code = serde_json::to_value(&e)
                                .ok()
                                .and_then(|v| {
                                    v.get("code").and_then(|c| c.as_str()).map(|s| s.to_owned())
                                })
                                .unwrap_or_default();
                            if code == "DISK_FULL" {
                                (ErrorCode::DiskFull, FailureReason::DiskFull)
                            } else if code == "PATH_INVALID" {
                                (ErrorCode::PathInvalid, FailureReason::PathInvalid)
                            } else {
                                (ErrorCode::DownloadStorageFailed, FailureReason::Internal)
                            }
                        })?;
                if !truncate {
                    if file_len < start_offset {
                        return Err((ErrorCode::DownloadStorageFailed, FailureReason::Internal));
                    }
                    if file_len > start_offset {
                        file.set_len(start_offset).map_err(map_writer_io_err)?;
                    }
                }
                let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
                writer
                    .seek(SeekFrom::Start(start_offset))
                    .map_err(map_writer_io_err)?;
                while let Some(chunk) = rx.blocking_recv() {
                    writer.write_all(&chunk).map_err(map_writer_io_err)?;
                }
                writer.flush().map_err(map_writer_io_err)?;
                Ok(())
            });

        let mut received_this_attempt: u64 = 0;
        let mut last_persist_at = Instant::now();
        let mut last_persist_bytes = start_offset;
        let max_artifact = self.0.config.max_artifact_bytes;

        let outcome: Result<(), AttemptOutcome> = loop {
            let next_chunk = match self
                .run_interruptible(pause, cancel, job_cancel, response.chunk())
                .await
            {
                Ok(res) => res,
                Err(kind) => break Err(AttemptOutcome::Interrupted(kind)),
            };

            match next_chunk {
                Ok(Some(chunk)) => {
                    let chunk_len = chunk.len() as u64;
                    let new_attempt = received_this_attempt.saturating_add(chunk_len);
                    let new_total = start_offset.saturating_add(new_attempt);

                    if new_total > max_artifact {
                        break Err(AttemptOutcome::PermanentFailure {
                            code: ErrorCode::LocalLimitExceeded,
                            reason: FailureReason::ResourceLimitExceeded,
                        });
                    }
                    if let Some(exp_body) = expected_body_len
                        && new_attempt > exp_body
                    {
                        break Err(AttemptOutcome::PermanentFailure {
                            code: ErrorCode::ProviderInvalidResponse,
                            reason: FailureReason::SizeMismatch,
                        });
                    }

                    if tx.send(chunk.to_vec()).await.is_err() {
                        break Err(AttemptOutcome::PermanentFailure {
                            code: ErrorCode::DownloadStorageFailed,
                            reason: FailureReason::Internal,
                        });
                    }

                    received_this_attempt = new_attempt;
                    self.update_live_progress(id, new_total, total_len, chunk_len);

                    // Throttled durable SQLite progress update (not every packet!).
                    if new_total.saturating_sub(last_persist_bytes)
                        >= self.0.config.progress_persist_bytes
                        || last_persist_at.elapsed() >= self.0.config.progress_persist_interval
                    {
                        let _ = store
                            .update_http_metadata_and_progress(
                                id,
                                new_total,
                                total_len,
                                etag,
                                last_modified,
                                supports_range,
                            )
                            .await;
                        last_persist_bytes = new_total;
                        last_persist_at = Instant::now();
                    }

                    if self.is_progress_event_due(id)
                        && let Ok(rec) = store.get(id).await
                    {
                        let _ = self.emit_change(&rec, true).await;
                    }
                }
                Ok(None) => break Ok(()),
                Err(err) => {
                    let reason = if err.is_timeout() {
                        FailureReason::NetworkTimeout
                    } else {
                        FailureReason::NetworkError
                    };
                    break Err(AttemptOutcome::Retryable {
                        code: ErrorCode::ProviderUnavailable,
                        reason,
                        retry_after: None,
                    });
                }
            }
        };

        drop(tx);
        let writer_res = writer_handle.await;
        let written_total = start_offset.saturating_add(received_this_attempt);

        match writer_res {
            Ok(Ok(())) => {}
            Ok(Err((code, reason))) => {
                if matches!(outcome, Err(AttemptOutcome::Interrupted(_))) {
                    return Err(outcome.unwrap_err());
                }
                return Err(AttemptOutcome::PermanentFailure { code, reason });
            }
            Err(_) => {
                return Err(AttemptOutcome::PermanentFailure {
                    code: ErrorCode::DownloadStorageFailed,
                    reason: FailureReason::Internal,
                });
            }
        }

        if let Err(err_outcome) = outcome {
            // Persist partial bytes on disk when paused/retryable/shutdown.
            if matches!(
                err_outcome,
                AttemptOutcome::Interrupted(InterruptKind::Paused | InterruptKind::Shutdown)
                    | AttemptOutcome::Retryable { .. }
            ) {
                let _ = store
                    .update_http_metadata_and_progress(
                        id,
                        written_total,
                        total_len,
                        etag,
                        last_modified,
                        supports_range,
                    )
                    .await;
            }
            return Err(err_outcome);
        }

        Ok(written_total)
    }

    async fn verify_part_on_disk(
        &self,
        id: DownloadId,
        expected_size: Option<u64>,
        expected_hashes: &ExpectedHashes,
    ) -> Result<VerifiedPart, (ErrorCode, FailureReason)> {
        let paths = self.0.paths.clone();
        let expected_hashes = expected_hashes.clone();
        tokio::task::spawn_blocking(move || {
            let mut file = paths
                .open_download_part_for_read(id)
                .map_err(|_| (ErrorCode::PathInvalid, FailureReason::PathInvalid))?;
            let (size_bytes, sha256, sha1, sha512) = compute_all_hashes(&mut file)
                .map_err(|_| (ErrorCode::LocalReadFailed, FailureReason::Internal))?;

            if let Some(exp) = expected_size
                && size_bytes != exp
            {
                return Err((ErrorCode::HashMismatch, FailureReason::SizeMismatch));
            }
            if !expected_hashes.matches_actual(&sha256, &sha1, &sha512) {
                return Err((ErrorCode::HashMismatch, FailureReason::HashMismatch));
            }

            let integrity_level = if expected_hashes.has_any() {
                IntegrityLevel::VerifiedExpectedHash
            } else {
                IntegrityLevel::LocalFingerprintOnly
            };
            Ok(VerifiedPart {
                size_bytes,
                sha256,
                sha1,
                sha512,
                integrity_level,
            })
        })
        .await
        .map_err(|_| (ErrorCode::DownloadStorageFailed, FailureReason::Internal))?
    }

    fn close_actions(
        &self,
        id: DownloadId,
        committing: bool,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> Option<InterruptKind> {
        let mut runtime = self.0.runtime.lock().unwrap();
        let interrupted = self.current_interrupt(pause, cancel, job_cancel);
        if interrupted.is_none()
            && let Some(control) = runtime.items.get_mut(&id)
        {
            control.pause_closed = true;
            control.cancel_closed = committing;
        }
        interrupted
    }

    async fn stage_and_commit(
        &self,
        store: &DownloadStore,
        record: &DownloadRecord,
        verified: VerifiedPart,
        pause: &CancellationToken,
        cancel: &CancellationToken,
        job_cancel: &CancellationToken,
    ) -> AttemptOutcome {
        let id = record.id;
        if let Some(kind) = self.current_interrupt(pause, cancel, job_cancel) {
            return AttemptOutcome::Interrupted(kind);
        }

        let Ok(staged) = store.transition_state(id, DownloadState::Staged).await else {
            return AttemptOutcome::PermanentFailure {
                code: ErrorCode::DownloadStorageFailed,
                reason: FailureReason::Internal,
            };
        };
        self.emit_change(&staged, true).await;

        let cache_lock = self.acquire_cache_lock(&verified.sha256).await;

        // Last safe reversible point before entering Committing: honor pending cancel/shutdown.
        if let Some(kind) = self.close_actions(id, true, pause, cancel, job_cancel) {
            drop(cache_lock);
            self.prune_cache_lock(&verified.sha256);
            return AttemptOutcome::Interrupted(kind);
        }

        let Ok(committing) = store.transition_state(id, DownloadState::Committing).await else {
            drop(cache_lock);
            self.prune_cache_lock(&verified.sha256);
            return AttemptOutcome::PermanentFailure {
                code: ErrorCode::DownloadStorageFailed,
                reason: FailureReason::Internal,
            };
        };
        self.emit_change(&committing, true).await;

        let paths = self.0.paths.clone();
        let sha256 = verified.sha256.clone();
        let rel_path = match tokio::task::spawn_blocking(move || {
            paths.publish_part_to_artifact_cache(id, &sha256)
        })
        .await
        {
            Ok(Ok(p)) => p,
            _ => {
                drop(cache_lock);
                self.prune_cache_lock(&verified.sha256);
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::DownloadStorageFailed,
                    reason: FailureReason::Internal,
                };
            }
        };

        let pinned = {
            let mut runtime = self.0.runtime.lock().unwrap();
            runtime.pin_pending_commit.insert(id);
            runtime.pinned_waiters.remove(&id).unwrap_or_default()
        };

        let committed = match store
            .commit_completed_and_upsert_cache_with_pin(
                id,
                record.source,
                verified.size_bytes,
                &verified.sha256,
                &verified.sha1,
                &verified.sha512,
                verified.integrity_level,
                &rel_path,
                pinned.len(),
            )
            .await
        {
            Ok(rec) => rec,
            Err(_) => {
                self.0
                    .runtime
                    .lock()
                    .unwrap()
                    .pin_pending_commit
                    .remove(&id);
                drop(cache_lock);
                self.prune_cache_lock(&verified.sha256);
                return AttemptOutcome::PermanentFailure {
                    code: ErrorCode::DownloadStorageFailed,
                    reason: FailureReason::Internal,
                };
            }
        };

        let late_pins = {
            let mut runtime = self.0.runtime.lock().unwrap();
            if !pinned.is_empty() {
                runtime.committed_pins.entry(id).or_default().extend(pinned);
            }
            runtime.pinned_waiters.remove(&id).unwrap_or_default()
        };
        let applied = !late_pins.is_empty()
            && store
                .set_cache_pin(&verified.sha256, late_pins.len() as i64)
                .await
                .is_ok();
        {
            let mut runtime = self.0.runtime.lock().unwrap();
            if applied {
                runtime
                    .committed_pins
                    .entry(id)
                    .or_default()
                    .extend(late_pins);
            }
            runtime.pin_pending_commit.remove(&id);
        }

        drop(cache_lock);
        self.prune_cache_lock(&verified.sha256);
        let _ = self.evict_cache_if_needed().await;
        self.emit_change(&committed, true).await;
        AttemptOutcome::CompletedDownload
    }

    async fn find_and_verify_cache_hit(
        &self,
        store: &DownloadStore,
        expected_size: Option<u64>,
        expected: &ExpectedHashes,
    ) -> Result<Option<(ArtifactCacheRecord, tokio::sync::OwnedMutexGuard<()>)>, AppError> {
        let Some(candidate) = store
            .find_cache_candidate(
                expected.sha256.as_deref(),
                expected.sha512.as_deref(),
                expected.sha1.as_deref(),
            )
            .await?
        else {
            return Ok(None);
        };
        let lock = self.acquire_cache_lock(&candidate.sha256).await;
        if self
            .verify_cached_record_on_disk(store, &candidate, expected_size, expected)
            .await?
        {
            Ok(Some((candidate, lock)))
        } else {
            drop(lock);
            self.prune_cache_lock(&candidate.sha256);
            Ok(None)
        }
    }

    async fn verify_cached_record_on_disk(
        &self,
        store: &DownloadStore,
        candidate: &ArtifactCacheRecord,
        expected_size: Option<u64>,
        expected: &ExpectedHashes,
    ) -> Result<bool, AppError> {
        if let Some(exp_size) = expected_size
            && candidate.size_bytes != exp_size
        {
            let _ = self.0.paths.remove_cached_artifact(&candidate.sha256);
            store.remove_cache_entry(&candidate.sha256).await?;
            return Ok(false);
        }

        let Some(mut file) = self
            .0
            .paths
            .open_cached_artifact_for_read(&candidate.sha256)?
        else {
            store.remove_cache_entry(&candidate.sha256).await?;
            return Ok(false);
        };

        let expected = expected.clone();
        let expected_sha256 = candidate.sha256.clone();
        let valid = tokio::task::spawn_blocking(move || {
            let Ok((actual_size, sha256, sha1, sha512)) = compute_all_hashes(&mut file) else {
                return false;
            };
            if let Some(exp_size) = expected_size
                && actual_size != exp_size
            {
                return false;
            }
            sha256.eq_ignore_ascii_case(&expected_sha256)
                && expected.matches_actual(&sha256, &sha1, &sha512)
        })
        .await
        .unwrap_or(false);

        if !valid {
            let _ = self.0.paths.remove_cached_artifact(&candidate.sha256);
            store.remove_cache_entry(&candidate.sha256).await?;
            return Ok(false);
        }
        Ok(true)
    }

    async fn acquire_cache_lock(&self, sha256: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mutex = {
            let mut locks = self.0.cache_locks.lock().unwrap();
            locks
                .entry(sha256.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        mutex.lock_owned().await
    }

    fn prune_cache_lock(&self, sha256: &str) {
        let mut locks = self.0.cache_locks.lock().unwrap();
        if let Some(entry) = locks.get(sha256)
            && Arc::strong_count(entry) == 1
        {
            locks.remove(sha256);
        }
    }

    fn is_progress_event_due(&self, id: DownloadId) -> bool {
        if self.0.events.receiver_count() == 0 {
            return false;
        }
        let runtime = self.0.runtime.lock().unwrap();
        let interval = self.0.config.progress_event_interval;
        runtime
            .items
            .get(&id)
            .and_then(|c| c.last_event_at)
            .is_none_or(|last| last.elapsed() >= interval)
    }

    fn register_waiter_with_pin(&self, id: DownloadId, pin_on_complete: bool) -> WaiterId {
        let waiter_id = WaiterId::generate();
        let (tx, _) = watch::channel(WaiterSignal::Pending);
        let mut runtime = self.0.runtime.lock().unwrap();
        runtime.waiters.entry(id).or_default().insert(
            waiter_id,
            DownloadWaiter {
                signal: tx,
                requires_pin: pin_on_complete,
            },
        );
        if pin_on_complete {
            runtime
                .pinned_waiters
                .entry(id)
                .or_default()
                .insert(waiter_id);
        }
        waiter_id
    }

    fn remove_waiter(&self, id: DownloadId, waiter_id: WaiterId) {
        let mut runtime = self.0.runtime.lock().unwrap();
        runtime.take_pending_pin(id, waiter_id);
        runtime.take_waiter(id, waiter_id);
    }

    fn consume_waiter(
        &self,
        id: DownloadId,
        waiter_id: WaiterId,
        completed: bool,
    ) -> Result<(), AppError> {
        let mut runtime = self.0.runtime.lock().unwrap();
        let waiter = runtime
            .take_waiter(id, waiter_id)
            .ok_or_else(|| AppError::new(ErrorCode::ProviderCancelled, "wait_download"))?;
        runtime.take_pending_pin(id, waiter_id);
        if completed && waiter.requires_pin && !runtime.take_committed_pin(id, waiter_id) {
            return Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "pin_download",
            ));
        }
        Ok(())
    }

    fn notify_waiters_finished(&self, id: DownloadId) {
        let runtime = self.0.runtime.lock().unwrap();
        if let Some(map) = runtime.waiters.get(&id) {
            for waiter in map.values() {
                waiter.signal.send_replace(WaiterSignal::Finished);
            }
        }
    }

    fn update_live_progress(
        &self,
        id: DownloadId,
        bytes_downloaded: u64,
        total_bytes: Option<u64>,
        delta: u64,
    ) {
        let mut runtime = self.0.runtime.lock().unwrap();
        let ctrl = runtime.items.entry(id).or_insert_with(ItemControl::new);
        ctrl.live_bytes_downloaded = Some(bytes_downloaded);
        if total_bytes.is_some() {
            ctrl.live_total_bytes = total_bytes;
        }
        ctrl.bytes_since_speed = ctrl.bytes_since_speed.saturating_add(delta);
        let elapsed = ctrl.last_speed_at.elapsed();
        if elapsed >= Duration::from_millis(200) {
            let instant_bps = ((ctrl.bytes_since_speed as f64) / elapsed.as_secs_f64()) as u64;
            ctrl.speed_bps = Some(match ctrl.speed_bps {
                Some(prev) => ((prev as f64 * 0.6) + (instant_bps as f64 * 0.4)) as u64,
                None => instant_bps,
            });
            ctrl.bytes_since_speed = 0;
            ctrl.last_speed_at = Instant::now();
        }
    }

    fn build_view(&self, record: &DownloadRecord) -> DownloadItemView {
        let runtime = self.0.runtime.lock().unwrap();
        let ctrl = runtime.items.get(&record.id);
        let bytes_downloaded = if record.state == DownloadState::Downloading {
            ctrl.and_then(|c| c.live_bytes_downloaded)
                .unwrap_or(record.bytes_downloaded)
                .max(record.bytes_downloaded)
        } else {
            record.bytes_downloaded
        };
        let total_bytes = record
            .total_bytes
            .or_else(|| ctrl.and_then(|c| c.live_total_bytes));
        let speed = if record.state == DownloadState::Downloading {
            ctrl.and_then(|c| c.speed_bps)
        } else {
            None
        };
        let eta_seconds = match (total_bytes, speed) {
            (Some(total), Some(bps)) if bps > 0 && total >= bytes_downloaded => {
                Some((total - bytes_downloaded) / bps)
            }
            _ => None,
        };
        let failure = if record.state == DownloadState::Failed {
            let code = record
                .error_code
                .as_deref()
                .and_then(parse_error_code)
                .unwrap_or(ErrorCode::JobFailed);
            let reason = record.failure_reason.unwrap_or(FailureReason::Internal);
            Some(DownloadFailureView {
                code,
                reason,
                message_key: code.message_key(),
                retryable: record.error_retryable,
            })
        } else {
            None
        };

        let mut available_actions = record.state.available_actions(record.error_retryable);
        if let Some(control) = ctrl {
            if control.pause_closed {
                available_actions.retain(|action| *action != DownloadAction::Pause);
            }
            if control.cancel_closed {
                available_actions.retain(|action| *action != DownloadAction::Cancel);
            }
        }
        if ctrl.is_some_and(|control| control.cancel.is_cancelled()) && !record.state.is_terminal()
        {
            available_actions.clear();
        }
        if runtime
            .waiters
            .get(&record.id)
            .is_some_and(|waiters| waiters.len() > 1)
        {
            available_actions.retain(|action| *action != DownloadAction::Cancel);
        }
        DownloadItemView {
            id: record.id,
            parent_job_id: record.parent_job_id,
            kind: record.kind,
            source: record.source,
            pool: record.pool,
            filename: record.filename.clone(),
            source_project_id: record.source_project_id.clone(),
            source_version_id: record.source_version_id.clone(),
            source_file_id: record.source_file_id.clone(),
            state: record.state,
            progress: DownloadProgress::new(bytes_downloaded, total_bytes, record.state),
            speed_bytes_per_sec: speed,
            eta_seconds,
            integrity_level: record.integrity_level,
            supports_range: record.supports_range,
            retry_count: record.retry_count,
            artifact_sha256: record.artifact_sha256.clone(),
            available_actions,
            failure,
            created_at: record.created_at.clone(),
            updated_at: record.updated_at.clone(),
        }
    }

    async fn emit_change(&self, record: &DownloadRecord, force: bool) -> DownloadItemView {
        let view = self.build_view(record);
        let should_emit = if force {
            let mut runtime = self.0.runtime.lock().unwrap();
            if let Some(ctrl) = runtime.items.get_mut(&record.id) {
                ctrl.last_event_at = Some(Instant::now());
            }
            true
        } else {
            let mut runtime = self.0.runtime.lock().unwrap();
            let interval = self.0.config.progress_event_interval;
            let ctrl = runtime
                .items
                .entry(record.id)
                .or_insert_with(ItemControl::new);
            let due = ctrl
                .last_event_at
                .is_none_or(|last| last.elapsed() >= interval);
            if due {
                ctrl.last_event_at = Some(Instant::now());
            }
            due
        };

        if should_emit && self.0.events.receiver_count() > 0 {
            let summary = if let Ok(all) = self.0.storage.downloads().list_activity().await {
                let views: Vec<_> = all.iter().map(|r| self.build_view(r)).collect();
                summarize_views(&views)
            } else {
                DownloadQueueSummary::default()
            };
            let seq = self.0.sequence.fetch_add(1, Ordering::AcqRel) + 1;
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let _ = self.0.events.send(DownloadChangedEvent {
                schema_version: 1,
                sequence: seq,
                timestamp,
                entity_id: record.id,
                item: view.clone(),
                summary,
            });
        }

        view
    }

    async fn report_aggregate_job_progress(&self, job: &JobContext) {
        if let Ok(all) = self.0.storage.downloads().list_all().await {
            let views: Vec<_> = all.iter().map(|r| self.build_view(r)).collect();
            let summary = summarize_views(&views);
            let progress = match summary.overall_percent.and_then(Percent::new) {
                Some(percent) => JobProgress::Determinate { percent },
                None => JobProgress::Indeterminate,
            };
            job.report_progress(progress);
        }
    }
}

fn summarize_views(items: &[DownloadItemView]) -> DownloadQueueSummary {
    let mut summary = DownloadQueueSummary {
        total_items: items.len(),
        ..Default::default()
    };
    let mut total_for_pct = 0u64;
    let mut downloaded_for_pct = 0u64;
    let mut all_active_known = true;

    for item in items {
        match item.state {
            DownloadState::Queued => summary.queued_count += 1,
            DownloadState::Paused => summary.paused_count += 1,
            DownloadState::Failed => summary.failed_count += 1,
            DownloadState::Completed => summary.completed_count += 1,
            DownloadState::Preparing
            | DownloadState::Downloading
            | DownloadState::Verifying
            | DownloadState::Staged
            | DownloadState::Committing
            | DownloadState::RetryWait
            | DownloadState::Recovering => summary.active_count += 1,
            DownloadState::WaitingForUser | DownloadState::Cancelled => {}
        }

        if !matches!(item.state, DownloadState::Cancelled) {
            summary.bytes_downloaded = summary
                .bytes_downloaded
                .saturating_add(item.progress.bytes_downloaded);
            match item.progress.total_bytes {
                Some(total) => {
                    summary.known_total_bytes = summary.known_total_bytes.saturating_add(total);
                    total_for_pct = total_for_pct.saturating_add(total);
                    downloaded_for_pct = downloaded_for_pct
                        .saturating_add(item.progress.bytes_downloaded.min(total));
                }
                None => {
                    summary.has_unknown_total = true;
                    all_active_known = false;
                }
            }
        }
        if let Some(speed) = item.speed_bytes_per_sec {
            summary.aggregate_speed_bytes_per_sec =
                summary.aggregate_speed_bytes_per_sec.saturating_add(speed);
        }
    }

    summary.overall_percent = if all_active_known && total_for_pct > 0 {
        Some((((downloaded_for_pct as u128) * 100) / (total_for_pct as u128)) as u8)
    } else {
        None
    };

    summary
}

fn compute_all_hashes(file: &mut std::fs::File) -> std::io::Result<(u64, String, String, String)> {
    let mut sha256 = Sha256::new();
    let mut sha1 = Sha1::new();
    let mut sha512 = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        let slice = &buf[..n];
        sha256.update(slice);
        sha1.update(slice);
        sha512.update(slice);
    }
    Ok((
        total,
        hex::encode(sha256.finalize()),
        hex::encode(sha1.finalize()),
        hex::encode(sha512.finalize()),
    ))
}

fn map_writer_io_err(error: std::io::Error) -> (ErrorCode, FailureReason) {
    if is_disk_full_error(&error) {
        (ErrorCode::DiskFull, FailureReason::DiskFull)
    } else {
        (ErrorCode::DownloadStorageFailed, FailureReason::Internal)
    }
}

fn parse_error_code(raw: &str) -> Option<ErrorCode> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

struct SafePublicDnsResolver;

impl reqwest::dns::Resolve for SafePublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || {
                (host.as_str(), 0).to_socket_addrs().map(|iter| {
                    iter.filter(|addr| is_public_ip(addr.ip()))
                        .collect::<Vec<SocketAddr>>()
                })
            })
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "no public IP addresses resolved",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests;
