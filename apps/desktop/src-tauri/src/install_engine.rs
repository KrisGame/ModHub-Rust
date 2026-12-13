//! Transactional installation engine applying verified `InstallPlan`s to
//! isolated profiles via `DownloadManager`, `AppPaths`, `ProfileLockRegistry`,
//! `ProfileSnapshotService`, and the durable SQLite install journal
//! (§11.3, INST-02–05, DEP-07, DEP-09).

mod local;
mod recovery;

pub(crate) use local::{
    ActivityPreview, ActivityRequest, ImportLocalRequest, ImportLocalResult, MAX_IMPORT_BYTES,
    SetActivityRequest,
};

use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use modhub::{
    dependencies::{
        DependencyObservation,
        compatibility::{Inputs, Metadata as CompatMetadata, Subject},
        graph::Selection,
        resolver::{
            ResolveRequest,
            preview::{
                ActionConfirmation, FreshnessCheck, InstallPlan, InstalledOrigin, PinMode,
                ReconciledActionKind, RemovalRequest, StaleReason, build_context_state_digest,
                compute_freshness_snapshot_with_state_digest,
            },
        },
    },
    downloads::{
        DownloadId, DownloadKind, DownloadPool, DownloadRequest, DownloadSource, DownloadState,
        ExpectedHashes, IntegrityLevel,
    },
    error::{AppError, ErrorCode},
    install::{
        ArchiveSafetyLimits, CommitStage, DiskBudgetInput, InstallBlockedReason,
        InstallChangedEvent, InstallFailureDetail, InstallOpAction, InstallOpCounts,
        InstallOpState, InstallPhase, InstallProgress, InstallTransactionId,
        InstallTransactionState, InstallTransactionView, IntegritySummary, ProfileRecoveryView,
        RecoveryChangedEvent, resolve_target_relative_path,
    },
    jobs::{JobContext, JobId, JobManager, JobOutcome, JobProgress},
    lockfile::{
        LOCKFILE_SCHEMA_VERSION, LockfileEntry, LockfileHashes, LockfileLoadOutcome,
        LockfileProvenance, ProfileInstalledEntry, ProfileLockfile, parse_lockfile_str,
        validate_lockfile,
    },
    matching::catalog::Membership,
    profiles::{Profile, ProfileId, ProfileLoader, ProfileState},
    providers::{ContentKind, DownloadAccess, ExternalKey, File, GameVersion, Loader, ProjectId},
};
use tokio::sync::{Notify, broadcast};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::{
    app_paths::backups::BackupEnvironment,
    downloads_manager::{AppPathsDiskSpaceChecker, DiskSpaceChecker, DownloadManager},
    storage::{
        Storage,
        install::{
            InstallOpRecord, NewInstallOp, NewInstallTransaction, NewProfileBackup,
            NewTransactionMigration, OpArtifactReady,
        },
        profile_snapshot::ResolvedProfileSnapshot,
    },
};

#[derive(Clone, Debug)]
pub(crate) struct InstallConfig {
    pub(crate) min_free_disk_margin: u64,
    pub(crate) lockfile_reserve_bytes: u64,
    pub(crate) unknown_artifact_estimate_bytes: u64,
    pub(crate) archive_limits: ArchiveSafetyLimits,
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            min_free_disk_margin: 16 * 1024 * 1024,
            lockfile_reserve_bytes: 512 * 1024,
            unknown_artifact_estimate_bytes: 4 * 1024 * 1024,
            archive_limits: ArchiveSafetyLimits::default(),
        }
    }
}

pub(crate) trait RuntimeGameGuard: Send + Sync {
    fn check_not_running(&self, profile: &Profile) -> Result<(), AppError>;
}

pub(crate) struct DefaultRuntimeGameGuard;

impl RuntimeGameGuard for DefaultRuntimeGameGuard {
    fn check_not_running(&self, profile: &Profile) -> Result<(), AppError> {
        if profile.state == ProfileState::Running {
            return Err(AppError::new(ErrorCode::ProfileLocked, "install_plan"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FaultPoint {
    AfterJournalCreate,
    AfterDownload,
    AfterStage(usize),
    DuringFirstBackup,
    AfterBackupBeforeRecord(usize),
    DuringApply(usize),
    AfterApplyBeforeOpRecord(usize),
    AfterFsApplied,
    BeforeLockfileWrite,
    AfterLockfileWriteBeforeStageRecord,
    BeforeSqliteCommit,
    AfterSqliteCommitBeforeFinalize,
    AfterFinalizeCompleted,
    DuringRollback,
    BeforeRecoveryDecision,
    AfterRecoveryLockfileRestore,
    DuringRecoveryRollbackOp(usize),
    BeforeRecoveryRollbackFinalize,
    BeforeRecoveryRollForwardCommit,
    BeforeRecoveryRollForwardFinalize,
    BeforeRecoveryCleanup,
}

#[cfg(test)]
pub(crate) trait FaultInjector: Send + Sync {
    fn check(&self, point: FaultPoint) -> Result<(), AppError>;
}

#[cfg(test)]
struct NoopFaultInjector;

#[cfg(test)]
impl FaultInjector for NoopFaultInjector {
    fn check(&self, _point: FaultPoint) -> Result<(), AppError> {
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProfileMigrationTarget {
    pub(crate) source_game_version: String,
    pub(crate) source_loader: ProfileLoader,
    pub(crate) source_loader_version: Option<String>,
    pub(crate) target_game_version: String,
    pub(crate) target_loader: ProfileLoader,
    pub(crate) target_loader_version: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct InstallPlanContext {
    pub(crate) pins: BTreeMap<ProjectId, PinMode>,
    pub(crate) workspace: Option<modhub::drafts::PersistentDraft>,
    pub(crate) memberships: Vec<Membership>,
    pub(crate) extra_metadata: BTreeMap<Subject, Vec<CompatMetadata>>,
    pub(crate) extra_observations: Vec<DependencyObservation>,
    pub(crate) project_kinds: BTreeMap<ProjectId, ContentKind>,
    pub(crate) removals: Vec<RemovalRequest>,
    pub(crate) confirmations: Vec<ActionConfirmation>,
    pub(crate) datapack_world: Option<String>,
    pub(crate) expected_profile_revision: Option<Uuid>,
    pub(crate) migration: Option<ProfileMigrationTarget>,
    pub(crate) disable_entry_keys: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ExecuteInstallRequest {
    pub(crate) profile_id: Uuid,
    pub(crate) plan: InstallPlan,
    pub(crate) context: InstallPlanContext,
}

#[derive(Clone)]
pub(crate) struct InstallEngine(Arc<Inner>);

struct Inner {
    storage: Storage,
    downloads: DownloadManager,
    jobs: JobManager,
    config: InstallConfig,
    disk_checker: Arc<dyn DiskSpaceChecker>,
    runtime_guard: Arc<dyn RuntimeGameGuard>,
    #[cfg(test)]
    fault_injector: Arc<dyn FaultInjector>,
    shutdown: CancellationToken,
    coordinator_notify: Arc<Notify>,
    events: broadcast::Sender<InstallChangedEvent>,
    recovery_events: broadcast::Sender<RecoveryChangedEvent>,
    sequence: AtomicU64,
    recovery_sequence: AtomicU64,
    checking_startup: AtomicBool,
    recovery_states: Mutex<BTreeMap<ProfileId, ProfileRecoveryView>>,
    runtime: Mutex<RuntimeState>,
    tracker: TaskTracker,
}

#[derive(Default)]
struct RuntimeState {
    coordinator_active: bool,
    coordinator_job_id: Option<JobId>,
    active_txs: BTreeMap<InstallTransactionId, CancellationToken>,
    committing_txs: BTreeSet<InstallTransactionId>,
    active_pins: BTreeMap<InstallTransactionId, Vec<String>>,
    activity: VecDeque<InstallTransactionView>,
    activity_downloads: BTreeMap<InstallTransactionId, BTreeSet<DownloadId>>,
}

#[derive(Clone)]
struct PlannedOpSpec {
    op_index: usize,
    action_kind: InstallOpAction,
    is_disable_toggle: bool,
    content_kind: ContentKind,
    target: Option<Selection>,
    target_file: Option<File>,
    target_version_number: Option<String>,
    target_provenance: Option<LockfileProvenance>,
    installed_entry: Option<ProfileInstalledEntry>,
    explicit: bool,
    pin: PinMode,
    source_rel_path: Option<String>,
    target_rel_path: Option<String>,
    expected_hashes: ExpectedHashes,
}

struct AcquiredArtifact {
    #[allow(dead_code)]
    download_id: Option<DownloadId>,
    sha256: String,
    sha1: String,
    sha512: String,
    size_bytes: u64,
    #[allow(dead_code)]
    integrity_level: IntegrityLevel,
}

struct PreparedTransaction {
    tx_id: InstallTransactionId,
    profile: Profile,
    source_revision: Uuid,
    target_revision: Uuid,
    source_state: ProfileState,
    ops: Vec<PlannedOpSpec>,
    counts: InstallOpCounts,
    total_download_bytes: Option<u64>,
    backup_bytes: u64,
    staging_bytes: u64,
    lockfile_had_previous: bool,
    lockfile_backup_rel_path: Option<String>,
    lockfile_backup_sha256: Option<String>,
    local_entry: Option<LockfileEntry>,
    migration: Option<ProfileMigrationTarget>,
    migration_backup_id: Option<Uuid>,
}

struct PinnedCacheGuard {
    downloads: DownloadManager,
    inner: Arc<Inner>,
    tx_id: InstallTransactionId,
    pins: Vec<String>,
}

impl PinnedCacheGuard {
    fn new(downloads: DownloadManager, inner: Arc<Inner>, tx_id: InstallTransactionId) -> Self {
        Self {
            downloads,
            inner,
            tx_id,
            pins: Vec::new(),
        }
    }

    fn track_pin(&mut self, sha256: &str) {
        let lower = sha256.to_ascii_lowercase();
        self.pins.push(lower.clone());
        self.inner
            .runtime
            .lock()
            .unwrap()
            .active_pins
            .entry(self.tx_id)
            .or_default()
            .push(lower);
    }

    async fn unpin_all(&mut self) {
        self.inner
            .runtime
            .lock()
            .unwrap()
            .active_pins
            .remove(&self.tx_id);
        for sha256 in self.pins.drain(..) {
            let _ = self.downloads.set_cache_pin(&sha256, -1).await;
        }
    }
}

impl Drop for PinnedCacheGuard {
    fn drop(&mut self) {
        self.inner
            .runtime
            .lock()
            .unwrap()
            .active_pins
            .remove(&self.tx_id);
        if self.pins.is_empty() {
            return;
        }
        let pins = std::mem::take(&mut self.pins);
        let downloads = self.downloads.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                for sha256 in pins {
                    let _ = downloads.set_cache_pin(&sha256, -1).await;
                }
            });
        }
    }
}

struct ActiveTxGuard {
    inner: Arc<Inner>,
    tx_id: InstallTransactionId,
}

impl Drop for ActiveTxGuard {
    fn drop(&mut self) {
        let mut runtime = self.inner.runtime.lock().unwrap();
        runtime.active_txs.remove(&self.tx_id);
        runtime.committing_txs.remove(&self.tx_id);
        if runtime.active_txs.is_empty() {
            self.inner.coordinator_notify.notify_one();
        }
    }
}

#[allow(dead_code)]
impl InstallEngine {
    pub(crate) fn new(
        storage: Storage,
        downloads: DownloadManager,
        jobs: JobManager,
    ) -> Result<Self, AppError> {
        Self::with_dependencies(
            storage,
            downloads,
            jobs,
            InstallConfig::default(),
            Arc::new(AppPathsDiskSpaceChecker),
            Arc::new(DefaultRuntimeGameGuard),
        )
    }

    pub(crate) fn with_dependencies(
        storage: Storage,
        downloads: DownloadManager,
        jobs: JobManager,
        config: InstallConfig,
        disk_checker: Arc<dyn DiskSpaceChecker>,
        runtime_guard: Arc<dyn RuntimeGameGuard>,
    ) -> Result<Self, AppError> {
        let (events, _) = broadcast::channel(64);
        let (recovery_events, _) = broadcast::channel(64);
        Ok(Self(Arc::new(Inner {
            storage,
            downloads,
            jobs,
            config,
            disk_checker,
            runtime_guard,
            #[cfg(test)]
            fault_injector: Arc::new(NoopFaultInjector),
            shutdown: CancellationToken::new(),
            coordinator_notify: Arc::new(Notify::new()),
            events,
            recovery_events,
            sequence: AtomicU64::new(0),
            recovery_sequence: AtomicU64::new(0),
            checking_startup: AtomicBool::new(false),
            recovery_states: Mutex::new(BTreeMap::new()),
            runtime: Mutex::new(RuntimeState::default()),
            tracker: TaskTracker::new(),
        })))
    }

    #[cfg(test)]
    pub(crate) fn with_test_faults(
        storage: Storage,
        downloads: DownloadManager,
        jobs: JobManager,
        config: InstallConfig,
        disk_checker: Arc<dyn DiskSpaceChecker>,
        runtime_guard: Arc<dyn RuntimeGameGuard>,
        fault_injector: Arc<dyn FaultInjector>,
    ) -> Result<Self, AppError> {
        let (events, _) = broadcast::channel(64);
        let (recovery_events, _) = broadcast::channel(64);
        Ok(Self(Arc::new(Inner {
            storage,
            downloads,
            jobs,
            config,
            disk_checker,
            runtime_guard,
            fault_injector,
            shutdown: CancellationToken::new(),
            coordinator_notify: Arc::new(Notify::new()),
            events,
            recovery_events,
            sequence: AtomicU64::new(0),
            recovery_sequence: AtomicU64::new(0),
            checking_startup: AtomicBool::new(false),
            recovery_states: Mutex::new(BTreeMap::new()),
            runtime: Mutex::new(RuntimeState::default()),
            tracker: TaskTracker::new(),
        })))
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<InstallChangedEvent> {
        self.0.events.subscribe()
    }

    pub(crate) fn activity_snapshot(
        &self,
    ) -> (
        Vec<InstallTransactionView>,
        Vec<(InstallTransactionId, DownloadId)>,
    ) {
        let runtime = self.0.runtime.lock().unwrap();
        let downloads = runtime
            .activity_downloads
            .iter()
            .flat_map(|(&tx, ids)| ids.iter().map(move |&id| (tx, id)))
            .collect();
        (runtime.activity.iter().cloned().collect(), downloads)
    }

    pub(crate) fn activity_job_id(&self) -> Option<JobId> {
        self.current_job_id()
    }

    pub(crate) async fn cancel_activity_transaction(
        &self,
        id: InstallTransactionId,
    ) -> Result<(), AppError> {
        let transaction = self.0.storage.install().get_transaction(id).await?;
        if transaction.state.is_cancellable() && self.cancel_transaction(id) {
            Ok(())
        } else {
            Err(AppError::invalid_request("cancel_activity_install"))
        }
    }

    pub(crate) fn cancel_transaction(&self, tx_id: InstallTransactionId) -> bool {
        let runtime = self.0.runtime.lock().unwrap();
        if !runtime.committing_txs.contains(&tx_id)
            && let Some(token) = runtime.active_txs.get(&tx_id)
        {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.0.shutdown.cancel();
        let job_id = {
            let mut runtime = self.0.runtime.lock().unwrap();
            for token in runtime.active_txs.values() {
                token.cancel();
            }
            runtime.coordinator_job_id.take()
        };
        if let Some(id) = job_id {
            let _ = self.0.jobs.cancel(id);
        }
        self.0.tracker.close();
        self.0.tracker.wait().await;
    }

    pub(crate) async fn execute_plan(
        &self,
        request: ExecuteInstallRequest,
        caller_cancel: CancellationToken,
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "install_plan";
        if self.0.shutdown.is_cancelled() || caller_cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }

        let profile_id = ProfileId::from_uuid(request.profile_id)?;
        let _profile_lock = self.0.storage.profile_locks().try_acquire(profile_id, OP)?;

        let tx_id = InstallTransactionId::generate();
        let combined_cancel = CancellationToken::new();

        let c1 = combined_cancel.clone();
        let caller_watch = caller_cancel.clone();
        let w1 = tauri::async_runtime::spawn(async move {
            caller_watch.cancelled().await;
            c1.cancel();
        });
        let c2 = combined_cancel.clone();
        let shutdown_watch = self.0.shutdown.clone();
        let w2 = tauri::async_runtime::spawn(async move {
            shutdown_watch.cancelled().await;
            c2.cancel();
        });

        {
            let mut runtime = self.0.runtime.lock().unwrap();
            runtime.active_txs.insert(tx_id, combined_cancel.clone());
        }
        let _active_guard = ActiveTxGuard {
            inner: Arc::clone(&self.0),
            tx_id,
        };

        let result = match self.ensure_coordinator_started().await {
            Ok(_coord_job_id) => {
                self.execute_locked_transaction(tx_id, profile_id, &request, &combined_cancel)
                    .await
            }
            Err(err) => Err(err),
        };

        w1.abort();
        w2.abort();
        result
    }

    async fn ensure_coordinator_started(&self) -> Result<Option<JobId>, AppError> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(250);
        loop {
            let mut job_events = self.0.jobs.subscribe();
            {
                let mut runtime = self.0.runtime.lock().unwrap();
                if runtime.coordinator_active {
                    return Ok(runtime.coordinator_job_id);
                }
                let engine = self.clone();
                match self
                    .0
                    .jobs
                    .start(move |job| async move { engine.run_coordinator(job).await })
                {
                    Ok(job_id) => {
                        runtime.coordinator_active = true;
                        runtime.coordinator_job_id = Some(job_id);
                        return Ok(Some(job_id));
                    }
                    Err(err) if err.code_eq(ErrorCode::JobCapacity) => {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            return Err(err);
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(AppError::new(ErrorCode::JobCapacity, "start_job"));
            }
            let _ = tokio::time::timeout(remaining, job_events.recv()).await;
        }
    }

    async fn run_coordinator(self, job: JobContext) -> Result<JobOutcome, AppError> {
        job.report_progress(JobProgress::Indeterminate);
        let job_cancel = job.child_cancellation_token();
        loop {
            if self.0.shutdown.is_cancelled() || job_cancel.is_cancelled() {
                let active: Vec<CancellationToken> = {
                    let runtime = self.0.runtime.lock().unwrap();
                    runtime.active_txs.values().cloned().collect()
                };
                for token in active {
                    token.cancel();
                }
                break;
            }
            let empty = {
                let mut runtime = self.0.runtime.lock().unwrap();
                if runtime.active_txs.is_empty() {
                    runtime.coordinator_active = false;
                    runtime.coordinator_job_id = None;
                    true
                } else {
                    false
                }
            };
            if empty {
                break;
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                self.0.coordinator_notify.notified(),
            )
            .await;
        }
        if job_cancel.is_cancelled() && !self.0.shutdown.is_cancelled() {
            Ok(JobOutcome::Cancelled)
        } else {
            Ok(JobOutcome::Completed)
        }
    }

    async fn execute_locked_transaction(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        request: &ExecuteInstallRequest,
        cancel: &CancellationToken,
    ) -> Result<InstallTransactionView, AppError> {
        let mut prepared = self
            .prepare_transaction(tx_id, profile_id, request, cancel)
            .await?;

        let mut pinned =
            PinnedCacheGuard::new(self.0.downloads.clone(), Arc::clone(&self.0), tx_id);
        let outcome = self
            .run_prepared_transaction(&mut prepared, request, &mut pinned, cancel)
            .await;
        pinned.unpin_all().await;
        outcome
    }

    async fn run_prepared_transaction(
        &self,
        prepared: &mut PreparedTransaction,
        request: &ExecuteInstallRequest,
        pinned: &mut PinnedCacheGuard,
        cancel: &CancellationToken,
    ) -> Result<InstallTransactionView, AppError> {
        let store = self.0.storage.install();
        let tx_id = prepared.tx_id;
        let profile_id = prepared.profile.id;
        let job_id = self.current_job_id();

        self.emit_progress_view(
            prepared,
            job_id,
            InstallTransactionState::Preparing,
            CommitStage::NotStarted,
            InstallProgress::indeterminate(InstallPhase::Preparing, 0, prepared.ops.len(), 0, None),
            IntegritySummary::default(),
            None,
        );

        // Phase 2: Acquire artifacts exclusively through DownloadManager + cache pins.
        let (acquired, integrity_summary) = match self
            .acquire_artifacts(prepared, job_id, pinned, cancel)
            .await
        {
            Ok(res) => res,
            Err((err, blocked)) => {
                let terminal = if cancel.is_cancelled() {
                    InstallTransactionState::Cancelled
                } else {
                    InstallTransactionState::Failed
                };
                let rec = store
                    .finalize_rollback_and_restore_profile(
                        tx_id,
                        profile_id,
                        prepared.source_revision,
                        prepared.source_state,
                        terminal,
                        Some((error_code_of(&err), blocked.as_ref())),
                    )
                    .await;
                if let Ok(rec) = rec {
                    self.emit_terminal_from_record(
                        prepared,
                        &rec,
                        integrity_summary_empty(),
                        Some(InstallFailureDetail {
                            code: error_code_of(&err),
                            message_key: error_code_of(&err).message_key().to_owned(),
                            retryable: false,
                            blocked_reason: blocked,
                        }),
                    );
                }
                return Err(err);
            }
        };

        #[cfg(test)]
        if let Err(err) = self.0.fault_injector.check(FaultPoint::AfterDownload) {
            let _ = store
                .finalize_rollback_and_restore_profile(
                    tx_id,
                    profile_id,
                    prepared.source_revision,
                    prepared.source_state,
                    InstallTransactionState::Failed,
                    Some((error_code_of(&err), None)),
                )
                .await;
            return Err(err);
        }

        // Phase 3: Post-download re-verification, disk budget, staging & archive safety.
        if let Err((err, blocked)) = self
            .reverify_and_stage(
                prepared,
                request,
                &acquired,
                integrity_summary,
                job_id,
                cancel,
            )
            .await
        {
            let paths = self.0.storage.paths().clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                paths.cleanup_install_tx_dirs(profile_id, tx_id)
            })
            .await;
            let terminal = if cancel.is_cancelled() {
                InstallTransactionState::Cancelled
            } else {
                InstallTransactionState::Failed
            };
            let _ = store
                .finalize_rollback_and_restore_profile(
                    tx_id,
                    profile_id,
                    prepared.source_revision,
                    prepared.source_state,
                    terminal,
                    Some((error_code_of(&err), blocked.as_ref())),
                )
                .await;
            return Err(err);
        }

        // Phase 4: Mark profile `installing`, back up existing targets & lockfile, and apply FS ops.
        if let Err((err, blocked)) = self
            .backup_and_apply(prepared, integrity_summary, job_id, cancel)
            .await
        {
            return Err(self
                .handle_post_backup_failure(
                    prepared,
                    err,
                    blocked,
                    cancel.is_cancelled(),
                    integrity_summary,
                )
                .await);
        }

        // Phase 5: Commit boundary (cancellation no longer interrupts mid-commit).
        self.commit_transaction(prepared, &acquired, integrity_summary, job_id, cancel)
            .await
    }

    async fn prepare_transaction(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        request: &ExecuteInstallRequest,
        cancel: &CancellationToken,
    ) -> Result<PreparedTransaction, AppError> {
        const OP: &str = "prepare_install_transaction";
        if cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }

        let profile = self.editable_profile(profile_id, OP).await?;

        if let Some(expected) = &request.context.workspace {
            let modhub::drafts::DraftLoadOutcome::Loaded(current) = self
                .0
                .storage
                .drafts()
                .get(Some(request.profile_id))
                .await?
            else {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            };
            if &current.draft != expected
                || current.draft.draft_revision != request.plan.revision()
                || current.profile_revision_changed
            {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            }
        }
        if let Some(expected_rev) = request.context.expected_profile_revision
            && profile.revision != expected_rev
        {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let env = request.plan.environment();
        let (migration_target, migration_backup_id, migration_backup_bytes) = if let Some(ref mig) =
            request.context.migration
        {
            if mig.target_loader == ProfileLoader::Vanilla && mig.target_loader_version.is_some() {
                return Err(AppError::invalid_request(OP));
            }
            if mig.source_game_version == mig.target_game_version
                && mig.source_loader == mig.target_loader
                && mig.source_loader_version == mig.target_loader_version
            {
                return Err(AppError::invalid_request(OP));
            }
            if profile.game_version != mig.source_game_version
                || profile.loader != mig.source_loader
                || profile.loader_version != mig.source_loader_version
            {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            }
            if env.game_version.0.as_str() != mig.target_game_version
                || env.loader != profile_loader_to_provider_loader(mig.target_loader)
                || env.loader_version != mig.target_loader_version
            {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            }
            let paths = self.0.storage.paths().clone();
            let pid = profile_id;
            let est = tauri::async_runtime::spawn_blocking(move || {
                paths.estimate_migration_backup_bytes(pid)
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
            (Some(mig.clone()), Some(Uuid::new_v4()), est)
        } else {
            if profile.game_version != env.game_version.0.as_str()
                || profile_loader_to_provider_loader(profile.loader) != env.loader
                || profile.loader_version != env.loader_version
            {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            }
            (None, None, 0)
        };

        if (request.plan.actions().is_empty() && migration_target.is_none())
            || request.plan.actions().len() > modhub::install::MAX_INSTALL_OPS
        {
            return Err(AppError::new(ErrorCode::InvalidRequest, OP));
        }

        let resolved = self
            .0
            .storage
            .profile_snapshots()
            .scan_profile(profile_id.as_uuid(), cancel.clone())
            .await?;

        self.verify_plan_against_snapshot(&request.plan, &request.context, &resolved)?;

        let (ops, counts, backup_bytes, staging_bytes, download_bytes_opt) = self
            .build_and_validate_ops(&request.plan, &request.context, &resolved)
            .await?;

        let total_backup_bytes = backup_bytes.saturating_add(migration_backup_bytes);
        self.check_pre_download_disk_budget(
            &ops,
            total_backup_bytes,
            staging_bytes,
            download_bytes_opt,
        )
        .await?;

        let prepared = PreparedTransaction {
            tx_id,
            source_revision: profile.revision,
            target_revision: Uuid::new_v4(),
            source_state: profile.state,
            profile,
            ops,
            counts,
            total_download_bytes: download_bytes_opt,
            backup_bytes: total_backup_bytes,
            staging_bytes,
            lockfile_had_previous: false,
            lockfile_backup_rel_path: None,
            lockfile_backup_sha256: None,
            local_entry: None,
            migration: migration_target,
            migration_backup_id,
        };
        self.create_journal(
            &prepared,
            request.plan.revision(),
            request.plan.freshness().snapshot_fingerprint.0.clone(),
            request.context.datapack_world.clone(),
        )
        .await?;
        Ok(prepared)
    }

    async fn editable_profile(
        &self,
        profile_id: ProfileId,
        op: &'static str,
    ) -> Result<Profile, AppError> {
        let profile = self.0.storage.profiles().get(profile_id.as_uuid()).await?;
        self.0.runtime_guard.check_not_running(&profile)?;
        match profile.state {
            ProfileState::Draft | ProfileState::Ready => {}
            ProfileState::Running | ProfileState::Installing | ProfileState::Deleting => {
                return Err(AppError::new(ErrorCode::ProfileLocked, op));
            }
            ProfileState::NeedsRepair => {
                return Err(AppError::new(ErrorCode::ProfileNeedsRepair, op));
            }
            ProfileState::Archived => {
                return Err(AppError::new(ErrorCode::ProfileInvalidState, op));
            }
        }

        if let Some(item) = self
            .0
            .storage
            .install()
            .inspect_incomplete_for_profile(profile_id)
            .await?
            .into_iter()
            .next()
        {
            match item {
                crate::storage::install::JournalInspectItem::Valid { tx, .. }
                    if tx.state == InstallTransactionState::NeedsRepair =>
                {
                    return Err(AppError::new(ErrorCode::ProfileNeedsRepair, op));
                }
                crate::storage::install::JournalInspectItem::UnsupportedVersion { .. }
                | crate::storage::install::JournalInspectItem::Corrupted { .. } => {
                    return Err(AppError::new(ErrorCode::ProfileNeedsRepair, op));
                }
                crate::storage::install::JournalInspectItem::Valid { .. } => {
                    return Err(AppError::new(ErrorCode::ProfileLocked, op));
                }
            }
        }

        Ok(profile)
    }

    async fn create_journal(
        &self,
        prepared: &PreparedTransaction,
        plan_revision: Uuid,
        plan_fingerprint: String,
        datapack_world: Option<String>,
    ) -> Result<(), AppError> {
        let new_ops: Vec<NewInstallOp> =
            prepared
                .ops
                .iter()
                .map(|op| NewInstallOp {
                    op_index: op.op_index,
                    action_kind: op.action_kind,
                    content_kind: op.content_kind.clone(),
                    target_project: op.target.as_ref().map(|s| s.project.clone()),
                    target_version: op.target.as_ref().map(|s| s.version.clone()),
                    target_file_id: op.target.as_ref().and_then(|s| s.file.clone()),
                    target_version_number: op.target_version_number.clone(),
                    target_provenance: op.target_provenance.clone(),
                    installed_entry_id: op.installed_entry.as_ref().map(|e| e.key.clone()),
                    installed_origin: op.installed_entry.as_ref().map(|e| e.origin),
                    installed_pin: op.installed_entry.as_ref().map(|e| e.pin),
                    explicit: op.explicit,
                    source_rel_path: op.source_rel_path.clone(),
                    target_rel_path: op.target_rel_path.clone(),
                    expected_size: op.target_file.as_ref().and_then(|f| f.size_bytes).or_else(
                        || {
                            prepared
                                .local_entry
                                .as_ref()
                                .and_then(|entry| entry.size_bytes)
                        },
                    ),
                    expected_sha256: op.expected_hashes.sha256.clone(),
                    expected_sha1: op.expected_hashes.sha1.clone(),
                    expected_sha512: op.expected_hashes.sha512.clone(),
                })
                .collect();

        let new_tx = NewInstallTransaction {
            id: prepared.tx_id,
            profile_id: prepared.profile.id,
            job_id: self.current_job_id(),
            source_revision: prepared.source_revision,
            target_revision: prepared.target_revision,
            source_profile_state: prepared.source_state,
            plan_revision,
            plan_fingerprint,
            datapack_world,
            ops: new_ops,
        };
        let migration = prepared
            .migration
            .as_ref()
            .zip(prepared.migration_backup_id)
            .map(|(mig, backup_id)| NewTransactionMigration {
                backup_id,
                source_game_version: mig.source_game_version.clone(),
                source_loader: mig.source_loader,
                source_loader_version: mig.source_loader_version.clone(),
                target_game_version: mig.target_game_version.clone(),
                target_loader: mig.target_loader,
                target_loader_version: mig.target_loader_version.clone(),
            });
        self.0
            .storage
            .install()
            .create_transaction_with_migration(&new_tx, migration.as_ref())
            .await?;

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::AfterJournalCreate)?;

        Ok(())
    }

    fn verify_plan_against_snapshot(
        &self,
        plan: &InstallPlan,
        context: &InstallPlanContext,
        resolved: &ResolvedProfileSnapshot,
    ) -> Result<(), AppError> {
        const OP: &str = "verify_install_plan";
        if !resolved.snapshot.complete || resolved.snapshot.stale {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        if matches!(
            resolved.snapshot.lockfile,
            modhub::lockfile::LockfileStatusSummary::Corrupted { .. }
                | modhub::lockfile::LockfileStatusSummary::UnsupportedVersion { .. }
        ) {
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }

        let live_freshness = compute_live_freshness(plan, context, resolved)?;
        match plan.verify_executable(&live_freshness) {
            FreshnessCheck::Fresh => {}
            FreshnessCheck::Stale(reasons) => {
                let code = map_stale_reasons_to_error(&reasons);
                return Err(AppError::new(code, OP));
            }
        }

        for action in plan.actions() {
            match &action.kind {
                ReconciledActionKind::Install
                | ReconciledActionKind::Keep
                | ReconciledActionKind::Upgrade { .. }
                | ReconciledActionKind::Downgrade { .. }
                | ReconciledActionKind::Replace { .. }
                | ReconciledActionKind::Remove { .. } => {
                    if let Some(ref req) = action.confirmation {
                        if !action.confirmed {
                            return Err(AppError::new(ErrorCode::PlanStale, OP));
                        }
                        let matching_conf = context.confirmations.iter().any(|c| {
                            c.token == req.token
                                && c.token.revision == plan.revision()
                                && c.token.profile_revision == resolved.profile.revision
                                && c.token.snapshot_fingerprint
                                    == live_freshness.snapshot_fingerprint
                        });
                        if !matching_conf {
                            return Err(AppError::new(ErrorCode::PlanStale, OP));
                        }
                    }
                }
                ReconciledActionKind::Manual { .. } => {
                    return Err(AppError::new(ErrorCode::FileRestricted, OP));
                }
                ReconciledActionKind::Unavailable => {
                    return Err(AppError::new(ErrorCode::FileRestricted, OP));
                }
                ReconciledActionKind::Conflict { .. } => {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
                ReconciledActionKind::RequiresConfirmation { .. } => {
                    return Err(AppError::new(ErrorCode::PlanStale, OP));
                }
            }
        }
        Ok(())
    }

    async fn build_and_validate_ops(
        &self,
        plan: &InstallPlan,
        context: &InstallPlanContext,
        resolved: &ResolvedProfileSnapshot,
    ) -> Result<(Vec<PlannedOpSpec>, InstallOpCounts, u64, u64, Option<u64>), AppError> {
        const OP: &str = "validate_install_ops";
        let snapshot_by_key: BTreeMap<&str, &ProfileInstalledEntry> = resolved
            .snapshot
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e))
            .collect();

        let mut ops = Vec::with_capacity(plan.actions().len());
        let mut counts = InstallOpCounts::default();
        let mut seen_target_paths: HashSet<String> = HashSet::new();
        let mut backup_bytes = 0u64;
        let mut staging_bytes = 0u64;
        let mut download_bytes = 0u64;
        let mut any_unknown_size = false;

        for (op_index, action) in plan.actions().iter().enumerate() {
            let mut action_kind = map_action_kind(&action.kind)?;
            let mut is_disable_toggle = false;

            let installed_entry = if let Some(ref inst) = action.installed {
                let entry = snapshot_by_key
                    .get(inst.key.as_str())
                    .copied()
                    .ok_or_else(|| AppError::new(ErrorCode::PlanStale, OP))?;

                if action_kind.mutates_disk() && is_protected_entry(entry) && !action.confirmed {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
                if !entry.present_on_disk {
                    return Err(AppError::new(ErrorCode::PlanStale, OP));
                }
                if action_kind == InstallOpAction::Remove
                    && context.disable_entry_keys.contains(&entry.key)
                {
                    if !entry.enabled
                        || entry.content_kind != ContentKind::Mod
                        || entry
                            .relative_path
                            .ends_with(modhub::lockfile::DISABLED_SUFFIX)
                    {
                        return Err(AppError::new(ErrorCode::InvalidRequest, OP));
                    }
                    action_kind = InstallOpAction::Replace;
                    is_disable_toggle = true;
                }
                if action_kind.needs_backup() {
                    backup_bytes = backup_bytes.saturating_add(entry.size_bytes.unwrap_or(0));
                }
                Some(entry.clone())
            } else {
                if action_kind.needs_backup() {
                    return Err(AppError::new(ErrorCode::InvalidRequest, OP));
                }
                None
            };

            match action_kind {
                InstallOpAction::Install => counts.install += 1,
                InstallOpAction::Keep => counts.keep += 1,
                InstallOpAction::Upgrade => counts.upgrade += 1,
                InstallOpAction::Downgrade => counts.downgrade += 1,
                InstallOpAction::Replace => counts.replace += 1,
                InstallOpAction::Remove => counts.remove += 1,
            }

            let (
                target,
                target_file,
                target_provenance,
                expected_hashes,
                content_kind,
                target_rel_path,
            ) = if is_disable_toggle {
                let entry = installed_entry
                    .as_ref()
                    .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
                let target_rel = format!(
                    "{}{}",
                    entry.relative_path,
                    modhub::lockfile::DISABLED_SUFFIX
                );
                let folded = target_rel.to_lowercase();
                if !seen_target_paths.insert(folded) {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
                let paths = self.0.storage.paths().clone();
                let pid = resolved.profile.id;
                let rel_clone = target_rel.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    paths.check_game_target_safety_and_collision(pid, &rel_clone, None)
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
                if let Some(size) = entry.size_bytes {
                    staging_bytes = staging_bytes.saturating_add(size);
                } else {
                    staging_bytes =
                        staging_bytes.saturating_add(self.0.config.unknown_artifact_estimate_bytes);
                }
                let expected_hashes = ExpectedHashes {
                    sha256: entry.actual_sha256.clone(),
                    sha1: None,
                    sha512: None,
                };
                let selection = match (&entry.project, &entry.version, &entry.file) {
                    (Some(p), Some(v), Some(f)) => Some(Selection {
                        project: p.clone(),
                        version: v.clone(),
                        file: Some(f.clone()),
                    }),
                    _ => None,
                };
                (
                    selection,
                    None,
                    Some(entry.provenance.clone()),
                    expected_hashes,
                    entry.content_kind.clone(),
                    Some(target_rel),
                )
            } else if action_kind.needs_artifact() {
                let target = action
                    .target
                    .clone()
                    .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
                let file = action
                    .target_file
                    .clone()
                    .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
                if !matches!(file.download, DownloadAccess::Direct { .. }) {
                    return Err(AppError::new(ErrorCode::FileRestricted, OP));
                }
                let expected_hashes =
                    ExpectedHashes::from_provider_hashes(file.hashes.as_deref().unwrap_or(&[]))?;
                let kind = resolve_trusted_content_kind(
                    &target.project,
                    installed_entry.as_ref(),
                    resolved,
                    context,
                )
                .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
                let rel_path = resolve_target_relative_path(
                    &kind,
                    &file.filename,
                    context.datapack_world.as_deref(),
                )
                .map_err(|reason| {
                    let code = match reason {
                        InstallBlockedReason::DatapackWorldRequired
                        | InstallBlockedReason::UnsupportedContentType => ErrorCode::InvalidRequest,
                        _ => ErrorCode::UnsafeArchive,
                    };
                    AppError::new(code, OP)
                })?;

                let folded = rel_path.to_lowercase();
                if !seen_target_paths.insert(folded) {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }

                let source_rel = installed_entry.as_ref().map(|e| e.relative_path.as_str());
                let paths = self.0.storage.paths().clone();
                let pid = resolved.profile.id;
                let rel_clone = rel_path.clone();
                let src_clone = source_rel.map(ToOwned::to_owned);
                tauri::async_runtime::spawn_blocking(move || {
                    paths.check_game_target_safety_and_collision(
                        pid,
                        &rel_clone,
                        src_clone.as_deref(),
                    )
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;

                if let Some(size) = file.size_bytes {
                    staging_bytes = staging_bytes.saturating_add(size);
                    download_bytes = download_bytes.saturating_add(size);
                } else {
                    any_unknown_size = true;
                    staging_bytes =
                        staging_bytes.saturating_add(self.0.config.unknown_artifact_estimate_bytes);
                }

                let prov = LockfileProvenance::from_provider_provenance(&file.provenance);
                (
                    Some(target),
                    Some(file),
                    Some(prov),
                    expected_hashes,
                    kind,
                    Some(rel_path),
                )
            } else {
                let kind = installed_entry
                    .as_ref()
                    .map(|e| e.content_kind.clone())
                    .unwrap_or(ContentKind::Mod);
                (
                    action.target.clone(),
                    None,
                    None,
                    ExpectedHashes::default(),
                    kind,
                    None,
                )
            };

            let source_rel_path = installed_entry.as_ref().map(|e| e.relative_path.clone());
            let explicit =
                action.selected_by_user || installed_entry.as_ref().is_some_and(|e| e.explicit);

            let target_version_number = if is_disable_toggle {
                installed_entry
                    .as_ref()
                    .and_then(|e| e.version_number.clone())
            } else {
                action.target_version_number.clone()
            };
            let pin = target
                .as_ref()
                .and_then(|item| context.pins.get(&item.project))
                .copied()
                .unwrap_or_default();
            ops.push(PlannedOpSpec {
                pin,
                op_index,
                action_kind,
                is_disable_toggle,
                content_kind,
                target,
                target_file,
                target_version_number,
                target_provenance,
                installed_entry,
                explicit,
                source_rel_path,
                target_rel_path,
                expected_hashes,
            });
        }

        let total_download_bytes = if any_unknown_size {
            None
        } else {
            Some(download_bytes)
        };
        Ok((
            ops,
            counts,
            backup_bytes,
            staging_bytes,
            total_download_bytes,
        ))
    }

    async fn check_pre_download_disk_budget(
        &self,
        ops: &[PlannedOpSpec],
        backup_bytes: u64,
        staging_bytes: u64,
        _download_bytes_opt: Option<u64>,
    ) -> Result<(), AppError> {
        let download_store = self.0.storage.downloads();
        let mut download_bytes_needed = 0u64;
        for op in ops {
            if !op.action_kind.needs_artifact() || op.is_disable_toggle {
                continue;
            }
            let cached = if op.expected_hashes.has_any() {
                download_store
                    .find_cache_candidate(
                        op.expected_hashes.sha256.as_deref(),
                        op.expected_hashes.sha512.as_deref(),
                        op.expected_hashes.sha1.as_deref(),
                    )
                    .await?
                    .is_some()
            } else {
                false
            };
            if !cached {
                let sz = op
                    .target_file
                    .as_ref()
                    .and_then(|f| f.size_bytes)
                    .unwrap_or(self.0.config.unknown_artifact_estimate_bytes);
                download_bytes_needed = download_bytes_needed.saturating_add(sz);
            }
        }
        let budget = DiskBudgetInput {
            download_bytes_needed,
            staging_bytes,
            backup_bytes,
            lockfile_bytes: self.0.config.lockfile_reserve_bytes,
            safety_margin_bytes: self.0.config.min_free_disk_margin,
        };
        self.ensure_disk_space(budget.total_required_bytes())
    }

    fn ensure_disk_space(&self, required_bytes: u64) -> Result<(), AppError> {
        let available = self
            .0
            .disk_checker
            .available_bytes(self.0.storage.paths())?;
        if available < required_bytes {
            return Err(AppError::new(
                ErrorCode::DiskFull,
                "check_install_disk_space",
            ));
        }
        Ok(())
    }

    async fn acquire_artifacts(
        &self,
        prepared: &PreparedTransaction,
        job_id: Option<JobId>,
        pinned: &mut PinnedCacheGuard,
        cancel: &CancellationToken,
    ) -> Result<
        (BTreeMap<usize, AcquiredArtifact>, IntegritySummary),
        (AppError, Option<InstallBlockedReason>),
    > {
        const OP: &str = "acquire_install_artifacts";
        let store = self.0.storage.install();
        store
            .transition_transaction_state(prepared.tx_id, InstallTransactionState::Downloading)
            .await
            .map_err(|e| (e, None))?;

        let mut acquired = BTreeMap::new();
        let mut integrity_summary = IntegritySummary::default();
        let artifact_ops: Vec<&PlannedOpSpec> = prepared
            .ops
            .iter()
            .filter(|op| op.action_kind.needs_artifact())
            .collect();
        let total_steps = artifact_ops.len();
        let mut bytes_processed = 0u64;

        for (step_idx, op) in artifact_ops.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
            }
            if op.is_disable_toggle {
                let source_rel = op
                    .source_rel_path
                    .clone()
                    .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
                let exp_size = op.installed_entry.as_ref().and_then(|e| e.size_bytes);
                let paths = self.0.storage.paths().clone();
                let pid = prepared.profile.id;
                let hash_cancel = cancel.clone();
                let (actual_size, actual_sha256, actual_sha1, actual_sha512) =
                    tauri::async_runtime::spawn_blocking(move || {
                        let mut file = paths.open_profile_content_file(pid, &source_rel)?;
                        compute_file_hashes_bounded(
                            &mut file,
                            exp_size.unwrap_or(u64::MAX),
                            Some(&hash_cancel),
                        )
                    })
                    .await
                    .map_err(|_| (AppError::new(ErrorCode::LocalReadFailed, OP), None))?
                    .map_err(|e| (e, None))?;
                if !op
                    .expected_hashes
                    .matches_actual(&actual_sha256, &actual_sha1, &actual_sha512)
                    || exp_size.is_some_and(|exp| exp != actual_size)
                {
                    return Err((
                        AppError::new(ErrorCode::PlanStale, OP),
                        Some(InstallBlockedReason::PlanStale),
                    ));
                }
                integrity_summary.record(IntegrityLevel::LocalFingerprintOnly);
                store
                    .record_op_artifact_ready(
                        prepared.tx_id,
                        op.op_index,
                        OpArtifactReady {
                            download_id: None,
                            actual_size,
                            actual_sha256: &actual_sha256,
                            actual_sha1: &actual_sha1,
                            actual_sha512: &actual_sha512,
                            integrity_level: IntegrityLevel::LocalFingerprintOnly,
                        },
                    )
                    .await
                    .map_err(|e| (e, None))?;
                acquired.insert(
                    op.op_index,
                    AcquiredArtifact {
                        download_id: None,
                        sha256: actual_sha256,
                        sha1: actual_sha1,
                        sha512: actual_sha512,
                        size_bytes: actual_size,
                        integrity_level: IntegrityLevel::LocalFingerprintOnly,
                    },
                );
                continue;
            }
            let target = op
                .target
                .as_ref()
                .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
            let file = op
                .target_file
                .as_ref()
                .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;

            let progress = match prepared.total_download_bytes {
                Some(total) => InstallProgress::determinate_bytes(
                    InstallPhase::Downloading,
                    step_idx,
                    total_steps,
                    bytes_processed,
                    total,
                    Some(file.filename.clone()),
                ),
                None => InstallProgress::indeterminate(
                    InstallPhase::Downloading,
                    step_idx,
                    total_steps,
                    bytes_processed,
                    Some(file.filename.clone()),
                ),
            };
            self.emit_progress_view(
                prepared,
                job_id,
                InstallTransactionState::Downloading,
                CommitStage::NotStarted,
                progress,
                integrity_summary,
                None,
            );

            let dl_req = DownloadRequest {
                parent_job_id: job_id,
                kind: content_kind_to_download_kind(&op.content_kind),
                pool: Some(DownloadPool::Artifact),
                priority: 20,
                source: DownloadSource::from(target.project.0.source()),
                project_id: Some(target.project.clone()),
                version_id: Some(target.version.clone()),
                file_id: Some(file.id.clone()),
                filename: file.filename.clone(),
                expected_size: file.size_bytes,
                expected_hashes: op.expected_hashes.clone(),
                access: file.download.clone(),
            };

            let enqueued = self
                .0
                .downloads
                .enqueue_pinned(dl_req)
                .await
                .map_err(|e| (e, None))?;

            let dl_id = enqueued.item.id;
            self.0
                .runtime
                .lock()
                .unwrap()
                .activity_downloads
                .entry(prepared.tx_id)
                .or_default()
                .insert(dl_id);
            let final_item = if let Some(waiter_id) = enqueued.waiter_id {
                let downloads = self.0.downloads.clone();
                match cancel
                    .run_until_cancelled(downloads.wait_for_download(dl_id, waiter_id))
                    .await
                {
                    None => {
                        downloads
                            .cancel_pinned_waiter_and_unpin(dl_id, waiter_id)
                            .await;
                        return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
                    }
                    Some(res) => res.map_err(|e| (e, None))?,
                }
            } else {
                enqueued.item
            };

            match final_item.state {
                DownloadState::Completed => {}
                DownloadState::WaitingForUser => {
                    return Err((
                        AppError::new(ErrorCode::FileRestricted, OP),
                        Some(InstallBlockedReason::DistributionRestricted),
                    ));
                }
                DownloadState::Cancelled => {
                    return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
                }
                DownloadState::Failed => {
                    let code = final_item
                        .failure
                        .as_ref()
                        .map(|f| f.code)
                        .unwrap_or(ErrorCode::DownloadStorageFailed);
                    return Err((AppError::new(code, OP), None));
                }
                _ => {
                    return Err((AppError::new(ErrorCode::DownloadInvalidState, OP), None));
                }
            }

            let sha256 = final_item.artifact_sha256.clone().ok_or_else(|| {
                (
                    AppError::new(ErrorCode::HashMismatch, OP),
                    Some(InstallBlockedReason::HashMismatch),
                )
            })?;

            // Track pin immediately after Completed so any subsequent failure
            // (including IntegrityLevel or HashMismatch) cleanly unpins it.
            pinned.track_pin(&sha256);

            // Strictly distinguish VerifiedExpectedHash vs LocalFingerprintOnly.
            if op.expected_hashes.has_any()
                && final_item.integrity_level != IntegrityLevel::VerifiedExpectedHash
            {
                return Err((
                    AppError::new(ErrorCode::HashMismatch, OP),
                    Some(InstallBlockedReason::HashMismatch),
                ));
            }

            // Verify actual cached file on disk before trusting it.
            let mut cached_file = self
                .0
                .downloads
                .read_verified_cached_artifact(&sha256, &op.expected_hashes, file.size_bytes)
                .await
                .map_err(|e| (e, None))?
                .ok_or_else(|| {
                    (
                        AppError::new(ErrorCode::HashMismatch, OP),
                        Some(InstallBlockedReason::HashMismatch),
                    )
                })?;

            let (actual_size, actual_sha256, actual_sha1, actual_sha512) =
                tauri::async_runtime::spawn_blocking(move || compute_file_hashes(&mut cached_file))
                    .await
                    .map_err(|_| (AppError::new(ErrorCode::LocalReadFailed, OP), None))?
                    .map_err(|e| (e, None))?;

            if !actual_sha256.eq_ignore_ascii_case(&sha256)
                || !op
                    .expected_hashes
                    .matches_actual(&actual_sha256, &actual_sha1, &actual_sha512)
                || file.size_bytes.is_some_and(|exp| exp != actual_size)
            {
                return Err((
                    AppError::new(ErrorCode::HashMismatch, OP),
                    Some(InstallBlockedReason::HashMismatch),
                ));
            }

            integrity_summary.record(final_item.integrity_level);
            bytes_processed = bytes_processed.saturating_add(actual_size);

            store
                .record_op_artifact_ready(
                    prepared.tx_id,
                    op.op_index,
                    OpArtifactReady {
                        download_id: Some(dl_id),
                        actual_size,
                        actual_sha256: &actual_sha256,
                        actual_sha1: &actual_sha1,
                        actual_sha512: &actual_sha512,
                        integrity_level: final_item.integrity_level,
                    },
                )
                .await
                .map_err(|e| (e, None))?;

            acquired.insert(
                op.op_index,
                AcquiredArtifact {
                    download_id: Some(dl_id),
                    sha256: actual_sha256,
                    sha1: actual_sha1,
                    sha512: actual_sha512,
                    size_bytes: actual_size,
                    integrity_level: final_item.integrity_level,
                },
            );
        }

        Ok((acquired, integrity_summary))
    }

    async fn reverify_and_stage(
        &self,
        prepared: &PreparedTransaction,
        request: &ExecuteInstallRequest,
        acquired: &BTreeMap<usize, AcquiredArtifact>,
        integrity_summary: IntegritySummary,
        job_id: Option<JobId>,
        cancel: &CancellationToken,
    ) -> Result<(), (AppError, Option<InstallBlockedReason>)> {
        const OP: &str = "reverify_install_plan";
        if cancel.is_cancelled() {
            return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
        }

        let store = self.0.storage.install();
        store
            .transition_transaction_state(prepared.tx_id, InstallTransactionState::Verifying)
            .await
            .map_err(|e| (e, None))?;

        self.emit_progress_view(
            prepared,
            job_id,
            InstallTransactionState::Verifying,
            CommitStage::NotStarted,
            InstallProgress::indeterminate(InstallPhase::Verifying, 0, prepared.ops.len(), 0, None),
            integrity_summary,
            None,
        );

        // Re-scan live profile snapshot & re-run InstallPlan::verify_executable
        // directly before staging/applying any filesystem mutations.
        let resolved = self
            .0
            .storage
            .profile_snapshots()
            .scan_profile(prepared.profile.id.as_uuid(), cancel.clone())
            .await
            .map_err(|e| (e, None))?;

        if resolved.profile.revision != prepared.source_revision {
            return Err((
                AppError::new(ErrorCode::ProfileRevisionMismatch, OP),
                Some(InstallBlockedReason::ProfileRevisionMismatch),
            ));
        }
        self.verify_plan_against_snapshot(&request.plan, &request.context, &resolved)
            .map_err(|e| (e, Some(InstallBlockedReason::PlanStale)))?;

        // Re-check disk budget for staging + backup + lockfile + margin.
        let mut actual_staging = 0u64;
        for art in acquired.values() {
            actual_staging = actual_staging.saturating_add(art.size_bytes);
        }
        let budget = DiskBudgetInput {
            download_bytes_needed: 0,
            staging_bytes: actual_staging.max(prepared.staging_bytes),
            backup_bytes: prepared.backup_bytes,
            lockfile_bytes: self.0.config.lockfile_reserve_bytes,
            safety_margin_bytes: self.0.config.min_free_disk_margin,
        };
        let needed = budget.total_required_bytes();
        let avail = self
            .0
            .disk_checker
            .available_bytes(self.0.storage.paths())
            .map_err(|e| (e, None))?;
        if avail < needed {
            return Err((
                AppError::new(ErrorCode::DiskFull, OP),
                Some(InstallBlockedReason::InsufficientDiskSpace {
                    required_bytes: needed,
                    available_bytes: avail,
                }),
            ));
        }

        // Re-check target safety/collisions and stage verified cache artifacts into
        // `profiles/<uuid>/meta/install/<tx_id>/staged/` with ZIP safety checks.
        for op in &prepared.ops {
            if cancel.is_cancelled() {
                return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
            }
            if !op.action_kind.needs_artifact() {
                continue;
            }
            let target_rel = op
                .target_rel_path
                .as_ref()
                .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
            let art = acquired
                .get(&op.op_index)
                .ok_or_else(|| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?;

            let paths = self.0.storage.paths().clone();
            let pid = prepared.profile.id;
            let target_clone = target_rel.clone();
            let src_clone = op.source_rel_path.clone();
            let is_disable_toggle = op.is_disable_toggle;
            tauri::async_runtime::spawn_blocking(move || {
                paths.check_game_target_safety_and_collision(
                    pid,
                    &target_clone,
                    if is_disable_toggle {
                        None
                    } else {
                        src_clone.as_deref()
                    },
                )
            })
            .await
            .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
            .map_err(|e| (e, None))?;

            let (expected_size, mut source_file) = if op.is_disable_toggle {
                let source_rel = op
                    .source_rel_path
                    .clone()
                    .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
                let exp_size = op.installed_entry.as_ref().and_then(|e| e.size_bytes);
                let paths = self.0.storage.paths().clone();
                let pid = prepared.profile.id;
                let f = tauri::async_runtime::spawn_blocking(move || {
                    paths.open_profile_content_file(pid, &source_rel)
                })
                .await
                .map_err(|_| (AppError::new(ErrorCode::LocalReadFailed, OP), None))?
                .map_err(|e| (e, None))?;
                (exp_size, f)
            } else {
                let expected_size = op.target_file.as_ref().and_then(|f| f.size_bytes);
                let cached_file = self
                    .0
                    .downloads
                    .read_verified_cached_artifact(&art.sha256, &op.expected_hashes, expected_size)
                    .await
                    .map_err(|e| (e, None))?
                    .ok_or_else(|| {
                        (
                            AppError::new(ErrorCode::HashMismatch, OP),
                            Some(InstallBlockedReason::HashMismatch),
                        )
                    })?;
                (expected_size, cached_file)
            };

            let paths = self.0.storage.paths().clone();
            let tx_id = prepared.tx_id;
            let op_idx = op.op_index;
            let exp_sha = art.sha256.clone();
            let limits = self.0.config.archive_limits;
            let stage_cancel = cancel.clone();
            let staged_meta = tauri::async_runtime::spawn_blocking(move || {
                paths.stage_verified_artifact_file(
                    pid,
                    tx_id,
                    op_idx,
                    &mut source_file,
                    expected_size,
                    &exp_sha,
                    &limits,
                    &stage_cancel,
                )
            })
            .await
            .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
            .map_err(|e| {
                let blocked = if e.code_eq(ErrorCode::UnsafeArchive) {
                    Some(InstallBlockedReason::UnsafeArchive)
                } else {
                    None
                };
                (e, blocked)
            })?;

            store
                .record_op_staged(prepared.tx_id, op.op_index, &staged_meta.rel_path)
                .await
                .map_err(|e| (e, None))?;

            #[cfg(test)]
            self.0
                .fault_injector
                .check(FaultPoint::AfterStage(op.op_index))
                .map_err(|e| (e, None))?;
        }

        Ok(())
    }

    async fn backup_and_apply(
        &self,
        prepared: &mut PreparedTransaction,
        integrity_summary: IntegritySummary,
        job_id: Option<JobId>,
        cancel: &CancellationToken,
    ) -> Result<(), (AppError, Option<InstallBlockedReason>)> {
        const OP: &str = "apply_install_transaction";
        if cancel.is_cancelled() {
            return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
        }

        let store = self.0.storage.install();
        store
            .mark_profile_installing(
                prepared.tx_id,
                prepared.profile.id,
                prepared.source_revision,
                prepared.source_state,
            )
            .await
            .map_err(|e| (e, None))?;

        let total_mutating = prepared
            .ops
            .iter()
            .filter(|op| op.action_kind.mutates_disk())
            .count();

        self.emit_progress_view(
            prepared,
            job_id,
            InstallTransactionState::BackingUp,
            CommitStage::NotStarted,
            InstallProgress::indeterminate(InstallPhase::BackingUp, 0, total_mutating, 0, None),
            integrity_summary,
            None,
        );

        // Back up existing lockfile.json (if present) BEFORE any file backup/apply
        // or rollback point so `lockfile_had_previous` is always accurate.
        let paths = self.0.storage.paths().clone();
        let pid = prepared.profile.id;
        let tx_id = prepared.tx_id;
        let lock_backup =
            tauri::async_runtime::spawn_blocking(move || paths.backup_profile_lockfile(pid, tx_id))
                .await
                .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
                .map_err(|e| (e, None))?;
        if let Some(ref lb) = lock_backup {
            prepared.lockfile_had_previous = true;
            prepared.lockfile_backup_rel_path = Some(lb.rel_path.clone());
            prepared.lockfile_backup_sha256 = Some(lb.sha256.clone());
            store
                .record_lockfile_backup(prepared.tx_id, true, Some(&lb.rel_path), Some(&lb.sha256))
                .await
                .map_err(|e| (e, None))?;
        }

        if let (Some(mig), Some(backup_id)) =
            (prepared.migration.as_ref(), prepared.migration_backup_id)
        {
            let paths = self.0.storage.paths().clone();
            let pid = prepared.profile.id;
            let source_rev = prepared.source_revision;
            let created_at = now_utc_iso();
            let src_env = BackupEnvironment {
                game_version: mig.source_game_version.clone(),
                loader: mig.source_loader,
                loader_version: mig.source_loader_version.clone(),
            };
            let dst_env = Some(BackupEnvironment {
                game_version: mig.target_game_version.clone(),
                loader: mig.target_loader,
                loader_version: mig.target_loader_version.clone(),
            });
            let created_backup = tauri::async_runtime::spawn_blocking(move || {
                paths.create_profile_safety_backup(
                    pid,
                    backup_id,
                    source_rev,
                    "profile_migration",
                    &created_at,
                    src_env,
                    dst_env,
                )
            })
            .await
            .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
            .map_err(|e| (e, None))?;

            store
                .record_migration_backup(
                    prepared.tx_id,
                    &NewProfileBackup {
                        id: created_backup.backup_id,
                        profile_id: prepared.profile.id,
                        tx_id: Some(prepared.tx_id),
                        profile_revision: prepared.source_revision,
                        reason: "profile_migration",
                        source_game_version: &mig.source_game_version,
                        source_loader: mig.source_loader,
                        source_loader_version: mig.source_loader_version.as_deref(),
                        target_game_version: Some(&mig.target_game_version),
                        target_loader: Some(mig.target_loader),
                        target_loader_version: mig.target_loader_version.as_deref(),
                        manifest_rel_path: &created_backup.manifest_rel_path,
                        manifest_sha256: &created_backup.manifest_sha256,
                        file_count: created_backup.file_count,
                        total_bytes: created_backup.total_bytes,
                    },
                )
                .await
                .map_err(|e| (e, None))?;
        }

        // Step 4a: Back up existing files before modifying or removing anything.
        #[cfg(test)]
        let mut fired_first_backup_fault = false;
        for op in &prepared.ops {
            if cancel.is_cancelled() {
                return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
            }
            if !op.action_kind.needs_backup() {
                continue;
            }
            #[cfg(test)]
            if !fired_first_backup_fault {
                fired_first_backup_fault = true;
                self.0
                    .fault_injector
                    .check(FaultPoint::DuringFirstBackup)
                    .map_err(|e| (e, None))?;
            }

            let source_rel = op
                .source_rel_path
                .as_ref()
                .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
            let exp_sha = op
                .installed_entry
                .as_ref()
                .and_then(|e| e.actual_sha256.clone());
            let exp_size = op.installed_entry.as_ref().and_then(|e| e.size_bytes);

            let paths = self.0.storage.paths().clone();
            let pid = prepared.profile.id;
            let tx_id = prepared.tx_id;
            let op_idx = op.op_index;
            let src_clone = source_rel.clone();
            let backup_meta = tauri::async_runtime::spawn_blocking(move || {
                paths.backup_profile_game_file(
                    pid,
                    tx_id,
                    op_idx,
                    &src_clone,
                    exp_sha.as_deref(),
                    exp_size,
                )
            })
            .await
            .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
            .map_err(|e| (e, None))?;

            #[cfg(test)]
            self.0
                .fault_injector
                .check(FaultPoint::AfterBackupBeforeRecord(op.op_index))
                .map_err(|e| (e, None))?;

            store
                .record_op_backed_up(
                    prepared.tx_id,
                    op.op_index,
                    &backup_meta.rel_path,
                    backup_meta.size_bytes,
                    &backup_meta.sha256,
                )
                .await
                .map_err(|e| (e, None))?;
        }

        // Step 4b: Apply filesystem changes. `Keep` actions NEVER touch disk.
        store
            .transition_transaction_state(prepared.tx_id, InstallTransactionState::Applying)
            .await
            .map_err(|e| (e, None))?;

        let mut applied_count = 0usize;
        for op in &prepared.ops {
            if cancel.is_cancelled() {
                return Err((AppError::new(ErrorCode::ProviderCancelled, OP), None));
            }
            if !op.action_kind.mutates_disk() {
                continue;
            }
            #[cfg(test)]
            self.0
                .fault_injector
                .check(FaultPoint::DuringApply(op.op_index))
                .map_err(|e| (e, None))?;

            self.emit_progress_view(
                prepared,
                job_id,
                InstallTransactionState::Applying,
                CommitStage::NotStarted,
                InstallProgress::indeterminate(
                    InstallPhase::Installing,
                    applied_count,
                    total_mutating,
                    0,
                    op.target_file
                        .as_ref()
                        .map(|f| f.filename.clone())
                        .or_else(|| op.installed_entry.as_ref().map(|e| e.filename.clone())),
                ),
                integrity_summary,
                None,
            );

            let paths = self.0.storage.paths().clone();
            let pid = prepared.profile.id;
            let tx_id = prepared.tx_id;
            match op.action_kind {
                InstallOpAction::Remove => {
                    let src_rel = op
                        .source_rel_path
                        .clone()
                        .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
                    tauri::async_runtime::spawn_blocking(move || {
                        paths.remove_game_file_for_install(pid, &src_rel)
                    })
                    .await
                    .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
                    .map_err(|e| (e, None))?;
                }
                InstallOpAction::Install
                | InstallOpAction::Upgrade
                | InstallOpAction::Downgrade
                | InstallOpAction::Replace => {
                    let staged_rel = format!("staged/{}.stage", op.op_index);
                    let target_rel = op
                        .target_rel_path
                        .clone()
                        .ok_or_else(|| (AppError::new(ErrorCode::InvalidRequest, OP), None))?;
                    let src_rel = op.source_rel_path.clone();
                    let local_hash = prepared
                        .local_entry
                        .as_ref()
                        .and_then(|entry| entry.hashes.sha256.clone());
                    tauri::async_runtime::spawn_blocking(move || {
                        if let Some(local_hash) = local_hash {
                            return paths.apply_local_staged_file(
                                pid,
                                tx_id,
                                &target_rel,
                                src_rel.as_deref(),
                                &local_hash,
                            );
                        }
                        paths.apply_staged_file_to_game(
                            pid,
                            tx_id,
                            &staged_rel,
                            &target_rel,
                            src_rel.as_deref(),
                        )
                    })
                    .await
                    .map_err(|_| (AppError::new(ErrorCode::InstallStorageFailed, OP), None))?
                    .map_err(|e| (e, None))?;
                }
                InstallOpAction::Keep => {}
            }

            #[cfg(test)]
            self.0
                .fault_injector
                .check(FaultPoint::AfterApplyBeforeOpRecord(op.op_index))
                .map_err(|e| (e, None))?;

            store
                .record_op_state(prepared.tx_id, op.op_index, InstallOpState::Applied)
                .await
                .map_err(|e| (e, None))?;
            applied_count += 1;
        }

        Ok(())
    }

    async fn commit_transaction(
        &self,
        prepared: &PreparedTransaction,
        acquired: &BTreeMap<usize, AcquiredArtifact>,
        integrity_summary: IntegritySummary,
        job_id: Option<JobId>,
        cancel: &CancellationToken,
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "commit_install_transaction";
        let accepts_commit = {
            let mut runtime = self.0.runtime.lock().unwrap();
            !cancel.is_cancelled() && runtime.committing_txs.insert(prepared.tx_id)
        };
        if !accepts_commit {
            return Err(self
                .handle_post_backup_failure(
                    prepared,
                    AppError::new(ErrorCode::ProviderCancelled, OP),
                    None,
                    true,
                    integrity_summary,
                )
                .await);
        }
        let store = self.0.storage.install();
        let tx_id = prepared.tx_id;
        let profile_id = prepared.profile.id;

        // Enter commit boundary: cancellation is NOT accepted mid-commit (§11.1).
        if let Err(err) = store
            .transition_transaction_state(tx_id, InstallTransactionState::Committing)
            .await
        {
            return Err(self
                .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                .await);
        }
        if let Err(err) = store
            .record_commit_stage(tx_id, CommitStage::FsApplied)
            .await
        {
            return Err(self
                .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                .await);
        }

        #[cfg(test)]
        if let Err(err) = self.0.fault_injector.check(FaultPoint::AfterFsApplied) {
            return Err(self
                .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                .await);
        }

        self.emit_progress_view(
            prepared,
            job_id,
            InstallTransactionState::Committing,
            CommitStage::FsApplied,
            InstallProgress::indeterminate(
                InstallPhase::Committing,
                prepared.ops.len(),
                prepared.ops.len(),
                0,
                None,
            ),
            integrity_summary,
            None,
        );

        let lockfile_bytes = match self.build_updated_lockfile_bytes(prepared, acquired).await {
            Ok(bytes) => bytes,
            Err(err) => {
                return Err(self
                    .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                    .await);
            }
        };

        #[cfg(test)]
        if let Err(err) = self.0.fault_injector.check(FaultPoint::BeforeLockfileWrite) {
            return Err(self
                .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                .await);
        }

        let paths = self.0.storage.paths().clone();
        let write_lock = tauri::async_runtime::spawn_blocking(move || {
            paths.publish_profile_lockfile(profile_id, tx_id, &lockfile_bytes)
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP));

        match write_lock {
            Ok(Ok(())) => {}
            Ok(Err(err)) | Err(err) => {
                return Err(self
                    .handle_post_backup_failure(prepared, err, None, false, integrity_summary)
                    .await);
            }
        }

        #[cfg(test)]
        if let Err(err) = self
            .0
            .fault_injector
            .check(FaultPoint::AfterLockfileWriteBeforeStageRecord)
        {
            let code = error_code_of(&err);
            let _ = store.mark_needs_repair(tx_id, profile_id, code, None).await;
            return Err(err);
        }

        if let Err(err) = store
            .record_commit_stage(tx_id, CommitStage::LockfileCommitted)
            .await
        {
            let code = error_code_of(&err);
            let _ = store.mark_needs_repair(tx_id, profile_id, code, None).await;
            return Err(err);
        }

        #[cfg(test)]
        let sqlite_commit_res = match self.0.fault_injector.check(FaultPoint::BeforeSqliteCommit) {
            Ok(()) => {
                store
                    .commit_profile_and_journal(
                        tx_id,
                        profile_id,
                        prepared.source_revision,
                        prepared.target_revision,
                    )
                    .await
            }
            Err(err) => Err(err),
        };
        #[cfg(not(test))]
        let sqlite_commit_res = store
            .commit_profile_and_journal(
                tx_id,
                profile_id,
                prepared.source_revision,
                prepared.target_revision,
            )
            .await;

        if let Err(err) = sqlite_commit_res {
            // Lockfile + FS already hold target state, SQLite commit failed:
            // Preserve durable journal and backups and mark profile `needs_repair`.
            let code = error_code_of(&err);
            if let Ok(rec) = store.mark_needs_repair(tx_id, profile_id, code, None).await {
                self.emit_terminal_from_record(
                    prepared,
                    &rec,
                    integrity_summary,
                    Some(InstallFailureDetail {
                        code,
                        message_key: code.message_key().to_owned(),
                        retryable: false,
                        blocked_reason: None,
                    }),
                );
            }
            return Err(err);
        }

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::AfterSqliteCommitBeforeFinalize)?;

        let finalized = match store.finalize_completed(tx_id).await {
            Ok(rec) => rec,
            Err(err) => {
                let code = error_code_of(&err);
                let _ = store.mark_needs_repair(tx_id, profile_id, code, None).await;
                return Err(err);
            }
        };

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::AfterFinalizeCompleted)?;

        // Only remove backups after verified SQLite + lockfile + FS commit AND finalize_completed.
        let paths = self.0.storage.paths().clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            paths.cleanup_install_tx_dirs(profile_id, tx_id)
        })
        .await;
        let view = self.build_view(
            prepared,
            &finalized,
            InstallProgress::determinate_bytes(
                InstallPhase::Completed,
                prepared.ops.len(),
                prepared.ops.len(),
                1,
                1,
                None,
            ),
            integrity_summary,
            None,
        );
        self.emit_view(view.clone());
        Ok(view)
    }

    async fn build_updated_lockfile_bytes(
        &self,
        prepared: &PreparedTransaction,
        acquired: &BTreeMap<usize, AcquiredArtifact>,
    ) -> Result<Vec<u8>, AppError> {
        const OP: &str = "build_updated_lockfile";
        let paths = self.0.storage.paths().clone();
        let pid = prepared.profile.id;
        let read_res =
            tauri::async_runtime::spawn_blocking(move || paths.read_profile_lockfile_bytes(pid))
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;

        let (target_game_version, target_loader, target_loader_version) =
            if let Some(ref mig) = prepared.migration {
                (
                    mig.target_game_version.clone(),
                    mig.target_loader,
                    mig.target_loader_version.clone(),
                )
            } else {
                (
                    prepared.profile.game_version.clone(),
                    prepared.profile.loader,
                    prepared.profile.loader_version.clone(),
                )
            };

        let mut lockfile = match read_res {
            crate::app_paths::LockfileReadBytes::Missing => ProfileLockfile {
                schema_version: LOCKFILE_SCHEMA_VERSION,
                profile_id: prepared.profile.id,
                profile_revision: prepared.target_revision,
                game_version: target_game_version,
                loader: target_loader,
                loader_version: target_loader_version,
                generated_at: now_utc_iso(),
                entries: Vec::new(),
            },
            crate::app_paths::LockfileReadBytes::Loaded { bytes, .. } => {
                let raw = std::str::from_utf8(&bytes)
                    .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
                match parse_lockfile_str(raw, prepared.profile.id) {
                    LockfileLoadOutcome::Valid(mut lf) => {
                        lf.profile_revision = prepared.target_revision;
                        lf.game_version = target_game_version;
                        lf.loader = target_loader;
                        lf.loader_version = target_loader_version;
                        lf.generated_at = now_utc_iso();
                        lf
                    }
                    _ => return Err(AppError::new(ErrorCode::InstallConflict, OP)),
                }
            }
            crate::app_paths::LockfileReadBytes::TooLarge
            | crate::app_paths::LockfileReadBytes::ConcurrentChange => {
                return Err(AppError::new(ErrorCode::InstallConflict, OP));
            }
        };

        let mut removed_entry_ids: HashSet<String> = HashSet::new();
        let mut disabled_updates: BTreeMap<String, (String, String)> = BTreeMap::new();
        for op in &prepared.ops {
            if op.is_disable_toggle {
                if let (Some(installed), Some(target_rel)) =
                    (&op.installed_entry, &op.target_rel_path)
                    && installed.in_lockfile
                {
                    let target_filename = target_rel
                        .rsplit('/')
                        .next()
                        .unwrap_or(target_rel)
                        .to_owned();
                    disabled_updates
                        .insert(installed.key.clone(), (target_rel.clone(), target_filename));
                }
                continue;
            }
            if matches!(
                op.action_kind,
                InstallOpAction::Remove
                    | InstallOpAction::Upgrade
                    | InstallOpAction::Downgrade
                    | InstallOpAction::Replace
            ) && let Some(ref installed) = op.installed_entry
            {
                removed_entry_ids.insert(installed.key.clone());
            }
        }
        lockfile
            .entries
            .retain(|e| !removed_entry_ids.contains(&e.entry_id));
        for entry in &mut lockfile.entries {
            if let Some((target_rel, target_filename)) = disabled_updates.get(&entry.entry_id) {
                entry.enabled = false;
                entry.relative_path = target_rel.clone();
                entry.filename = target_filename.clone();
            }
        }

        let now_str = now_utc_iso();
        for op in &prepared.ops {
            if !op.action_kind.needs_artifact() || op.is_disable_toggle {
                continue;
            }
            if let Some(ref entry) = prepared.local_entry {
                lockfile.entries.push(entry.clone());
                break;
            }
            let target = op
                .target
                .as_ref()
                .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
            let file = op
                .target_file
                .as_ref()
                .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
            let rel_path = op
                .target_rel_path
                .as_ref()
                .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, OP))?;
            let art = acquired
                .get(&op.op_index)
                .ok_or_else(|| AppError::new(ErrorCode::InstallStorageFailed, OP))?;

            let entry_id = format!("managed:{}", Uuid::new_v4().hyphenated());
            lockfile.entries.push(LockfileEntry {
                entry_id,
                content_kind: op.content_kind.clone(),
                relative_path: rel_path.clone(),
                filename: file.filename.clone(),
                enabled: true,
                origin: InstalledOrigin::Managed,
                pin: op.pin,
                explicit: op.explicit,
                project: Some(target.project.clone()),
                version: Some(target.version.clone()),
                file: Some(file.clone().id),
                version_number: op.target_version_number.clone(),
                size_bytes: Some(art.size_bytes),
                hashes: LockfileHashes {
                    sha256: Some(art.sha256.clone()),
                    sha1: Some(art.sha1.clone()),
                    sha512: Some(art.sha512.clone()),
                },
                provenance: op.target_provenance.clone().unwrap_or_default(),
                installed_at: Some(now_str.clone()),
            });
        }

        validate_lockfile(&lockfile, prepared.profile.id)
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        serde_json::to_vec_pretty(&lockfile)
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))
    }

    async fn handle_post_backup_failure(
        &self,
        prepared: &PreparedTransaction,
        original_err: AppError,
        blocked: Option<InstallBlockedReason>,
        was_cancelled: bool,
        integrity_summary: IntegritySummary,
    ) -> AppError {
        let store = self.0.storage.install();
        let tx_id = prepared.tx_id;
        let profile_id = prepared.profile.id;

        if let Err(rb_err) = self
            .rollback_filesystem_from_journal(prepared, integrity_summary)
            .await
        {
            // Rollback failed: preserve journal + backups, mark profile `needs_repair`.
            let code = error_code_of(&rb_err);
            if let Ok(rec) = store
                .mark_needs_repair(tx_id, profile_id, code, blocked.as_ref())
                .await
            {
                self.emit_terminal_from_record(
                    prepared,
                    &rec,
                    integrity_summary,
                    Some(InstallFailureDetail {
                        code,
                        message_key: code.message_key().to_owned(),
                        retryable: false,
                        blocked_reason: blocked,
                    }),
                );
            }
            return rb_err;
        }

        // Rollback succeeded: finalize durable SQLite state FIRST, then clean up tx dirs.
        let terminal_state = if was_cancelled {
            InstallTransactionState::Cancelled
        } else {
            InstallTransactionState::RolledBack
        };
        let code = error_code_of(&original_err);
        if let Ok(rec) = store
            .finalize_rollback_and_restore_profile(
                tx_id,
                profile_id,
                prepared.source_revision,
                prepared.source_state,
                terminal_state,
                Some((code, blocked.as_ref())),
            )
            .await
        {
            let paths = self.0.storage.paths().clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                paths.cleanup_install_tx_dirs(profile_id, tx_id)
            })
            .await;
            self.emit_terminal_from_record(
                prepared,
                &rec,
                integrity_summary,
                Some(InstallFailureDetail {
                    code,
                    message_key: code.message_key().to_owned(),
                    retryable: false,
                    blocked_reason: blocked,
                }),
            );
        }
        original_err
    }

    async fn rollback_filesystem_from_journal(
        &self,
        prepared: &PreparedTransaction,
        integrity_summary: IntegritySummary,
    ) -> Result<(), AppError> {
        const OP: &str = "rollback_install_transaction";
        let store = self.0.storage.install();
        let tx_id = prepared.tx_id;
        let profile_id = prepared.profile.id;

        let _ = store
            .transition_transaction_state(tx_id, InstallTransactionState::RollingBack)
            .await;

        self.emit_progress_view(
            prepared,
            self.current_job_id(),
            InstallTransactionState::RollingBack,
            CommitStage::NotStarted,
            InstallProgress::indeterminate(
                InstallPhase::RollingBack,
                0,
                prepared.ops.len(),
                0,
                None,
            ),
            integrity_summary,
            None,
        );

        #[cfg(test)]
        self.0.fault_injector.check(FaultPoint::DuringRollback)?;

        let tx_record = store.get_transaction(tx_id).await?;
        let ops: Vec<InstallOpRecord> = store.list_ops(tx_id).await?;

        // Only restore/remove lockfile if commit_stage progressed past NotStarted
        // (i.e., `lockfile.json` might have been written/replaced).
        if tx_record.commit_stage != CommitStage::NotStarted {
            let paths = self.0.storage.paths().clone();
            let had_prev = tx_record.lockfile_had_previous;
            let lb_rel = tx_record.lockfile_backup_rel_path.clone();
            let lb_sha = tx_record.lockfile_backup_sha256.clone();
            tauri::async_runtime::spawn_blocking(move || {
                paths.restore_profile_lockfile(
                    profile_id,
                    tx_id,
                    had_prev,
                    lb_rel.as_deref(),
                    lb_sha.as_deref(),
                )
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
        }

        // Roll back operations in reverse order.
        for op in ops.into_iter().rev() {
            if !op.action_kind.mutates_disk() {
                continue;
            }
            let local = op.is_local_content();
            if local
                && op.staged_rel_path.is_some()
                && let Some(expected) = op.backup_sha256.clone()
            {
                let paths = self.0.storage.paths().clone();
                let verified = tauri::async_runtime::spawn_blocking(move || {
                    paths.verify_local_quarantine(profile_id, tx_id, &expected)
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
                if !verified {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
            }
            let should_remove_target = match op.op_state {
                InstallOpState::Applied => true,
                InstallOpState::Staged | InstallOpState::BackedUp => {
                    op.source_rel_path.as_deref() != op.target_rel_path.as_deref()
                }
                _ => false,
            };
            if should_remove_target && let Some(ref target_rel) = op.target_rel_path {
                let paths = self.0.storage.paths().clone();
                let target_clone = target_rel.clone();
                let exp_sha = op.actual_sha256.clone();
                let fail_on_mismatch = op.op_state == InstallOpState::Applied;
                tauri::async_runtime::spawn_blocking(move || {
                    if local {
                        let hash = exp_sha
                            .as_deref()
                            .ok_or_else(|| AppError::new(ErrorCode::HashMismatch, OP))?;
                        return paths.remove_owned_local_target(
                            profile_id,
                            tx_id,
                            &target_clone,
                            hash,
                        );
                    }
                    paths.remove_game_file_if_exists_for_rollback(
                        profile_id,
                        &target_clone,
                        exp_sha.as_deref(),
                        fail_on_mismatch,
                    )
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
            }

            if let (Some(backup_rel), Some(backup_sha), Some(source_rel)) =
                (op.backup_rel_path, op.backup_sha256, op.source_rel_path)
            {
                let paths = self.0.storage.paths().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if local {
                        return paths.restore_local_backup(
                            profile_id,
                            tx_id,
                            &backup_rel,
                            &backup_sha,
                            &source_rel,
                        );
                    }
                    paths.restore_backup_to_game(
                        profile_id,
                        tx_id,
                        &backup_rel,
                        &backup_sha,
                        &source_rel,
                    )
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))??;
            }

            if op.op_state != InstallOpState::Pending {
                let _ = store
                    .record_op_state(tx_id, op.op_index, InstallOpState::RolledBack)
                    .await;
            }
        }

        Ok(())
    }

    fn current_job_id(&self) -> Option<JobId> {
        self.0.runtime.lock().unwrap().coordinator_job_id
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_progress_view(
        &self,
        prepared: &PreparedTransaction,
        job_id: Option<JobId>,
        state: InstallTransactionState,
        commit_stage: CommitStage,
        progress: InstallProgress,
        integrity_summary: IntegritySummary,
        failure: Option<InstallFailureDetail>,
    ) {
        let view = InstallTransactionView {
            transaction_id: prepared.tx_id,
            profile_id: prepared.profile.id,
            job_id,
            source_revision: prepared.source_revision,
            target_revision: prepared.target_revision,
            state,
            phase: state.phase(),
            commit_stage,
            progress,
            counts: prepared.counts,
            integrity_summary,
            failure,
            cancellable: state.is_cancellable(),
            updated_at: now_utc_iso(),
        };
        self.emit_view(view);
    }

    fn emit_terminal_from_record(
        &self,
        prepared: &PreparedTransaction,
        record: &crate::storage::install::InstallTransactionRecord,
        integrity_summary: IntegritySummary,
        failure: Option<InstallFailureDetail>,
    ) {
        let progress = InstallProgress::indeterminate(
            record.state.phase(),
            prepared.ops.len(),
            prepared.ops.len(),
            0,
            None,
        );
        let view = self.build_view(prepared, record, progress, integrity_summary, failure);
        self.emit_view(view);
    }

    fn build_view(
        &self,
        prepared: &PreparedTransaction,
        record: &crate::storage::install::InstallTransactionRecord,
        progress: InstallProgress,
        integrity_summary: IntegritySummary,
        failure: Option<InstallFailureDetail>,
    ) -> InstallTransactionView {
        InstallTransactionView {
            transaction_id: record.id,
            profile_id: record.profile_id,
            job_id: record.job_id,
            source_revision: record.source_revision,
            target_revision: record.target_revision,
            state: record.state,
            phase: record.state.phase(),
            commit_stage: record.commit_stage,
            progress,
            counts: prepared.counts,
            integrity_summary,
            failure,
            cancellable: record.state.is_cancellable(),
            updated_at: record.updated_at.clone(),
        }
    }

    fn emit_view(&self, transaction: InstallTransactionView) {
        // Keep all live transactions and a bounded tail of observed terminal views.
        let mut runtime = self.0.runtime.lock().unwrap();
        if let Some(position) = runtime
            .activity
            .iter()
            .position(|view| view.transaction_id == transaction.transaction_id)
        {
            runtime.activity.remove(position);
        }
        runtime.activity.push_front(transaction.clone());
        if let Some(position) = runtime
            .activity
            .iter()
            .enumerate()
            .filter_map(|(index, view)| view.state.is_terminal().then_some(index))
            .nth(64)
            && let Some(evicted) = runtime.activity.remove(position)
        {
            runtime.activity_downloads.remove(&evicted.transaction_id);
        }
        let seq = self.0.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let _ = self.0.events.send(InstallChangedEvent {
            schema_version: 1,
            sequence: seq,
            timestamp: ts,
            entity_id: transaction.transaction_id,
            transaction,
        });
    }
}

fn compute_live_freshness(
    plan: &InstallPlan,
    context: &InstallPlanContext,
    resolved: &ResolvedProfileSnapshot,
) -> Result<modhub::dependencies::resolver::preview::FreshnessSnapshot, AppError> {
    const OP: &str = "verify_install_freshness";
    let (game_version, loader, loader_version) = if let Some(ref mig) = context.migration {
        if resolved.profile.game_version != mig.source_game_version
            || resolved.profile.loader != mig.source_loader
            || resolved.profile.loader_version != mig.source_loader_version
        {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        let gv = GameVersion(
            ExternalKey::try_from(mig.target_game_version.clone())
                .map_err(|_| AppError::new(ErrorCode::InvalidRequest, OP))?,
        );
        (
            gv,
            profile_loader_to_provider_loader(mig.target_loader),
            mig.target_loader_version.clone(),
        )
    } else {
        let gv = GameVersion(
            ExternalKey::try_from(resolved.profile.game_version.clone())
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?,
        );
        (
            gv,
            profile_loader_to_provider_loader(resolved.profile.loader),
            resolved.profile.loader_version.clone(),
        )
    };
    let mut observations = context.extra_observations.clone();
    observations.extend(resolved.local_observations.iter().cloned());

    let resolve_request = ResolveRequest {
        revision: plan.revision(),
        roots: plan.selections(),
        game_version,
        loader,
        memberships: &context.memberships,
        observations: &observations,
    };

    let mut merged_meta = context.extra_metadata.clone();
    for sel in plan.selections() {
        if let Some(kind) = context.project_kinds.get(&sel.project) {
            merged_meta
                .entry(Subject::Project(sel.project.clone()))
                .or_insert_with(|| {
                    vec![CompatMetadata {
                        kind: Some(kind.clone()),
                        ..Default::default()
                    }]
                });
        }
    }
    for project in resolved.project_kinds.keys() {
        merged_meta.remove(&Subject::Project(project.clone()));
    }
    for (subject, records) in &resolved.local_metadata {
        merged_meta
            .entry(subject.clone())
            .or_default()
            .extend(records.iter().cloned());
    }

    let inputs = Inputs {
        loader_version,
        java_version: plan.environment().java_version.clone(),
        side: plan.environment().side,
        installed: &[],
        metadata: merged_meta,
    };
    let resolver_snapshot = resolved.snapshot.to_resolver_snapshot();
    let reconciliation = modhub::dependencies::resolver::preview::ReconciliationRequest {
        policy: plan.policy(),
        relationship_choices: plan.relationship_choices(),
        snapshot: &resolver_snapshot,
        removals: &context.removals,
        confirmations: &context.confirmations,
    };
    let state_digest = build_context_state_digest(
        Some(&resolved.snapshot.state_fingerprint),
        context.datapack_world.as_deref(),
    );
    let state_digest = bind_disabled_entries(state_digest, &context.disable_entry_keys)?;
    let state_digest = bind_workspace(state_digest, context.workspace.as_ref())?;
    compute_freshness_snapshot_with_state_digest(
        &resolve_request,
        &inputs,
        &reconciliation,
        state_digest.as_deref(),
    )
    .map_err(AppError::from)
}

fn resolve_trusted_content_kind(
    project: &ProjectId,
    installed: Option<&ProfileInstalledEntry>,
    resolved: &ResolvedProfileSnapshot,
    context: &InstallPlanContext,
) -> Option<ContentKind> {
    if let Some(entry) = installed {
        return Some(entry.content_kind.clone());
    }
    if let Some(kind) = resolved.project_kinds.get(project) {
        return Some(kind.clone());
    }
    if let Some(records) = context
        .extra_metadata
        .get(&Subject::Project(project.clone()))
        && let Some(kind) = records.iter().find_map(|m| m.kind.clone())
    {
        return Some(kind);
    }
    context.project_kinds.get(project).cloned()
}

fn is_protected_entry(entry: &ProfileInstalledEntry) -> bool {
    entry.pin != PinMode::None
        || entry.origin == InstalledOrigin::Manual
        || entry.origin == InstalledOrigin::Unknown
        || entry.locally_modified
        || !entry.in_lockfile
}

fn map_action_kind(kind: &ReconciledActionKind) -> Result<InstallOpAction, AppError> {
    match kind {
        ReconciledActionKind::Install => Ok(InstallOpAction::Install),
        ReconciledActionKind::Keep => Ok(InstallOpAction::Keep),
        ReconciledActionKind::Upgrade { .. } => Ok(InstallOpAction::Upgrade),
        ReconciledActionKind::Downgrade { .. } => Ok(InstallOpAction::Downgrade),
        ReconciledActionKind::Replace { .. } => Ok(InstallOpAction::Replace),
        ReconciledActionKind::Remove { .. } => Ok(InstallOpAction::Remove),
        ReconciledActionKind::Manual { .. } | ReconciledActionKind::Unavailable => Err(
            AppError::new(ErrorCode::FileRestricted, "validate_install_ops"),
        ),
        ReconciledActionKind::Conflict { .. } => Err(AppError::new(
            ErrorCode::InstallConflict,
            "validate_install_ops",
        )),
        ReconciledActionKind::RequiresConfirmation { .. } => {
            Err(AppError::new(ErrorCode::PlanStale, "validate_install_ops"))
        }
    }
}

fn map_stale_reasons_to_error(reasons: &[StaleReason]) -> ErrorCode {
    for reason in reasons {
        match reason {
            StaleReason::ProfileRevisionMismatch { .. } => {
                return ErrorCode::ProfileRevisionMismatch;
            }
            StaleReason::UnavailableArtifacts { .. } => return ErrorCode::FileRestricted,
            _ => {}
        }
    }
    ErrorCode::PlanStale
}

fn profile_loader_to_provider_loader(loader: ProfileLoader) -> Loader {
    match loader {
        ProfileLoader::Vanilla => Loader::Other("vanilla".to_owned()),
        ProfileLoader::Fabric => Loader::Fabric,
        ProfileLoader::Forge => Loader::Forge,
        ProfileLoader::NeoForge => Loader::NeoForge,
        ProfileLoader::Quilt => Loader::Quilt,
    }
}

fn content_kind_to_download_kind(kind: &ContentKind) -> DownloadKind {
    match kind {
        ContentKind::Mod => DownloadKind::Mod,
        ContentKind::ResourcePack => DownloadKind::ResourcePack,
        ContentKind::ShaderPack => DownloadKind::ShaderPack,
        ContentKind::DataPack => DownloadKind::DataPack,
        ContentKind::World => DownloadKind::World,
        ContentKind::Modpack => DownloadKind::Modpack,
        ContentKind::Other(_) => DownloadKind::Other,
    }
}

fn compute_file_hashes(
    file: &mut std::fs::File,
) -> Result<(u64, String, String, String), AppError> {
    compute_file_hashes_bounded(file, u64::MAX, None)
}

fn compute_file_hashes_bounded(
    file: &mut std::fs::File,
    limit: u64,
    cancel: Option<&CancellationToken>,
) -> Result<(u64, String, String, String), AppError> {
    use sha1::Sha1;
    use sha2::{Digest, Sha256, Sha512};
    use std::io::{Read, Seek, SeekFrom};

    file.seek(SeekFrom::Start(0))
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "hash_cached_artifact"))?;
    let mut h256 = Sha256::new();
    let mut h1 = Sha1::new();
    let mut h512 = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "hash_cached_artifact",
            ));
        }
        let n = file
            .read(&mut buf)
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "hash_cached_artifact"))?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        h256.update(slice);
        h1.update(slice);
        h512.update(slice);
        total = total.saturating_add(n as u64);
        if total > limit {
            return Err(AppError::new(
                ErrorCode::HashMismatch,
                "hash_cached_artifact",
            ));
        }
    }
    Ok((
        total,
        hex::encode(h256.finalize()),
        hex::encode(h1.finalize()),
        hex::encode(h512.finalize()),
    ))
}

fn error_code_of(err: &AppError) -> ErrorCode {
    let val = serde_json::to_value(err).unwrap_or_default();
    val.get("code")
        .and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok())
        .unwrap_or(ErrorCode::InstallStorageFailed)
}

fn integrity_summary_empty() -> IntegritySummary {
    IntegritySummary::default()
}

fn now_utc_iso() -> String {
    let ts = time::OffsetDateTime::now_utc();
    ts.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

trait AppErrorExt {
    fn code_eq(&self, code: ErrorCode) -> bool;
}

impl AppErrorExt for AppError {
    fn code_eq(&self, code: ErrorCode) -> bool {
        error_code_of(self) == code
    }
}

#[cfg(test)]
mod tests;

// Disable and remove share a resolver removal. Their confirmations must not be interchangeable.
pub(crate) fn bind_disabled_entries(
    digest: Option<String>,
    keys: &BTreeSet<String>,
) -> Result<Option<String>, AppError> {
    if keys.is_empty() {
        return Ok(digest);
    }
    let encoded = serde_json::to_string(keys)
        .map_err(|_| AppError::invalid_request("preview_profile_migration"))?;
    Ok(Some(format!(
        "{}:disable:{encoded}",
        digest.unwrap_or_default()
    )))
}

// The resolver hashes this context, including target pins, before issuing confirmation tokens.
pub(crate) fn bind_workspace(
    digest: Option<String>,
    draft: Option<&modhub::drafts::PersistentDraft>,
) -> Result<Option<String>, AppError> {
    let Some(draft) = draft else {
        return Ok(digest);
    };
    let encoded = serde_json::to_string(draft)
        .map_err(|_| AppError::invalid_request("preview_installation"))?;
    Ok(Some(format!(
        "{}:workspace:{encoded}",
        digest.unwrap_or_default()
    )))
}
