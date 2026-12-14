//! Crash recovery and installation repair engine (§11.3, INST-01).
//!
//! Reuses `InstallEngine`, `InstallJournalStore`, `ProfileService`,
//! `ProfileLockRegistry`, `AppPaths`, `DownloadManager`, `JobManager`,
//! `DiskSpaceChecker`, and `RuntimeGameGuard` without creating a second
//! transactional mechanism.

use std::collections::BTreeSet;

use modhub::{
    downloads::DownloadId,
    error::{AppError, ErrorCode},
    install::{
        CommitStage, InstallBlockedReason, InstallFailureDetail, InstallOpAction, InstallOpState,
        InstallPhase, InstallProgress, InstallTransactionId, InstallTransactionState,
        ProfileLockReason, ProfileRecoveryStatus, ProfileRecoveryView, RecoveryActivitySnapshot,
        RecoveryActivitySummary, RecoveryChangedEvent, RecoveryDiagnosticCode, RecoveryOutcomeKind,
    },
    lockfile::{LockfileLoadOutcome, ProfileLockfile, parse_lockfile_str},
    profiles::{Profile, ProfileId, ProfileState},
};

use crate::{
    app_paths::{LockfileReadBytes, install::InspectedFileState},
    storage::install::{
        InstallOpRecord, InstallTransactionRecord, JournalInspectItem, TransactionMigrationRecord,
    },
};

#[cfg(test)]
use super::FaultPoint;
use super::{InstallEngine, error_code_of, now_utc_iso};

enum ObservedLockfile {
    Missing,
    Valid(ProfileLockfile),
    Corrupted,
    UnsupportedVersion,
    UnsafeRedirect,
}

enum ObservedLockfileBackup {
    NotExpected,
    Missing,
    Verified(ProfileLockfile),
    Corrupted,
    UnsafeRedirect,
}

#[derive(Clone, Debug)]
enum ObservedBackupFile {
    NotNeeded,
    Missing,
    Verified { size_bytes: u64 },
    Corrupted,
    UnsafeRedirect,
}

#[derive(Clone, Debug)]
enum ObservedGameFile {
    Missing,
    Present { sha256: String, size_bytes: u64 },
    UnsafeRedirect,
}

struct ObservedOp {
    source_file: Option<ObservedGameFile>,
    target_file: Option<ObservedGameFile>,
    backup_file: ObservedBackupFile,
    staged_present: bool,
    staged_unsafe: bool,
    local_conflict: bool,
}

struct ObservedTxState {
    profile_dir_unsafe: bool,
    lockfile: ObservedLockfile,
    lockfile_backup: ObservedLockfileBackup,
    ops: Vec<ObservedOp>,
}

enum RecoveryDecision {
    CleanupCompleted,
    RollForward,
    Rollback {
        restore_lockfile: bool,
        restore_ops: Vec<usize>,
        remove_targets: Vec<usize>,
    },
    NeedsRepair(Vec<RecoveryDiagnosticCode>),
}

impl InstallEngine {
    pub(crate) fn subscribe_recovery(
        &self,
    ) -> tokio::sync::broadcast::Receiver<RecoveryChangedEvent> {
        self.0.recovery_events.subscribe()
    }

    pub(crate) fn recovery_snapshot(&self) -> RecoveryActivitySnapshot {
        let map = self.0.recovery_states.lock().unwrap();
        let profiles: Vec<ProfileRecoveryView> = map.values().cloned().collect();
        let summary = RecoveryActivitySummary::from_views(&profiles);
        RecoveryActivitySnapshot {
            checking_startup: self
                .0
                .checking_startup
                .load(std::sync::atomic::Ordering::Acquire),
            summary,
            profiles,
            updated_at: now_utc_iso(),
        }
    }

    /// Automatic startup recovery (§11.3, INST-01): discovers incomplete
    /// transactions, `installing`/`needs_repair` profiles, and leftover
    /// `meta/install/` directories, recovers each affected profile under an
    /// exclusive per-profile lock without blocking healthy profiles, and
    /// reconciles leaked `artifact_cache` pins and aborted downloads.
    pub(crate) async fn recover_on_startup(&self) -> Result<RecoveryActivitySnapshot, AppError> {
        use std::sync::atomic::Ordering;
        self.0.checking_startup.store(true, Ordering::Release);

        let store = self.0.storage.install();
        let items = store.inspect_incomplete_transactions().await?;
        let installing_profiles = store
            .list_profiles_in_state(ProfileState::Installing)
            .await?;
        let repair_profiles = store
            .list_profiles_in_state(ProfileState::NeedsRepair)
            .await?;

        let paths = self.0.storage.paths().clone();
        let dir_profiles = tauri::async_runtime::spawn_blocking(move || {
            paths.list_profiles_with_install_tx_dirs()
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "recovery_scan"))??;

        let mut candidates: BTreeSet<ProfileId> = BTreeSet::new();
        for item in &items {
            match item {
                JournalInspectItem::Valid { tx, .. } => {
                    candidates.insert(tx.profile_id);
                }
                JournalInspectItem::UnsupportedVersion {
                    profile_id: Some(pid),
                    ..
                }
                | JournalInspectItem::Corrupted {
                    profile_id: Some(pid),
                    ..
                } => {
                    candidates.insert(*pid);
                }
                _ => {}
            }
        }
        candidates.extend(installing_profiles);
        candidates.extend(repair_profiles);
        candidates.extend(dir_profiles);

        for profile_id in candidates {
            match self.recover_profile(profile_id.as_uuid()).await {
                Ok(_) => {}
                Err(err) if super::error_code_of(&err) == ErrorCode::ProfileLocked => {
                    // Profile is currently running or locked by another operation; leave untouched.
                }
                Err(_) => {
                    // Per-profile failures are isolated so healthy profiles still recover.
                }
            }
        }

        let active_pins = self.collect_active_in_memory_pins();
        let _ = self
            .0
            .downloads
            .reconcile_cache_pins_and_evict(&active_pins)
            .await;

        self.0.checking_startup.store(false, Ordering::Release);
        Ok(self.recovery_snapshot())
    }

    /// Inspects and recovers a single profile (e.g., on profile open or explicit
    /// repair). Returns `Ok(None)` immediately when the profile is healthy and
    /// has no incomplete transactions or leftover install directories.
    pub(crate) async fn recover_profile(
        &self,
        profile_id_raw: uuid::Uuid,
    ) -> Result<Option<ProfileRecoveryView>, AppError> {
        const OP: &str = "recover_profile";
        let profile_id = ProfileId::from_uuid(profile_id_raw)?;

        // Fast check before acquiring an exclusive lock on healthy profiles.
        if !self.profile_needs_recovery_check(profile_id).await? {
            return Ok(None);
        }

        let _profile_lock = self.0.storage.profile_locks().try_acquire(profile_id, OP)?;
        self.recover_locked_profile(profile_id).await
    }

    pub(crate) async fn profile_needs_recovery_check(
        &self,
        profile_id: ProfileId,
    ) -> Result<bool, AppError> {
        let profile = match self.0.storage.profiles().get(profile_id.as_uuid()).await {
            Ok(p) => p,
            Err(e) if error_code_of(&e) == ErrorCode::ProfileNotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if matches!(
            profile.state,
            ProfileState::Installing | ProfileState::NeedsRepair
        ) {
            return Ok(true);
        }
        if !self
            .0
            .storage
            .install()
            .inspect_incomplete_for_profile(profile_id)
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        let paths = self.0.storage.paths().clone();
        let has_dirs = tauri::async_runtime::spawn_blocking(move || {
            match paths.list_profile_install_tx_dirs(profile_id) {
                Ok(dirs) => Ok(!dirs.is_empty()),
                Err(e) if error_code_of(&e) == ErrorCode::PathInvalid => Ok(true),
                Err(e) => Err(e),
            }
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "recovery_precheck"))??;
        Ok(has_dirs)
    }

    async fn recover_locked_profile(
        &self,
        profile_id: ProfileId,
    ) -> Result<Option<ProfileRecoveryView>, AppError> {
        const OP: &str = "recover_profile";
        let store = self.0.storage.install();

        let profile = match self.0.storage.profiles().get(profile_id.as_uuid()).await {
            Ok(p) => p,
            Err(e) if error_code_of(&e) == ErrorCode::ProfileNotFound => return Ok(None),
            Err(e) => return Err(e),
        };

        self.0.runtime_guard.check_not_running(&profile)?;
        if profile.state == ProfileState::Deleting {
            return Ok(None);
        }

        self.emit_recovery_view(ProfileRecoveryView {
            profile_id,
            transaction_id: None,
            status: ProfileRecoveryStatus::CheckingIncomplete,
            phase: InstallPhase::CheckingRecovery,
            profile_state: profile.state,
            commit_stage: None,
            outcome: None,
            lock_reason: Some(ProfileLockReason::CheckingRecovery),
            progress: InstallProgress::indeterminate(InstallPhase::CheckingRecovery, 0, 1, 0, None),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        });

        let items = store.inspect_incomplete_for_profile(profile_id).await?;
        let mut valid_items: Vec<(Box<InstallTransactionRecord>, Vec<InstallOpRecord>)> =
            Vec::new();
        let mut journal_diagnostics: Vec<RecoveryDiagnosticCode> = Vec::new();

        for item in items {
            match item {
                JournalInspectItem::Valid { tx, ops } => valid_items.push((tx, ops)),
                JournalInspectItem::UnsupportedVersion { .. } => {
                    journal_diagnostics.push(RecoveryDiagnosticCode::UnsupportedJournalVersion);
                }
                JournalInspectItem::Corrupted { reason, .. } => {
                    journal_diagnostics.push(reason);
                }
            }
        }

        if !journal_diagnostics.is_empty() {
            let _ = store.mark_profile_needs_repair_only(profile_id).await;
            let view = self.build_needs_repair_view(
                profile_id,
                None,
                None,
                ErrorCode::ProfileNeedsRepair,
                journal_diagnostics,
            );
            self.emit_recovery_view(view.clone());
            return Ok(Some(view));
        }

        if valid_items.len() > 1 {
            let _ = store.mark_profile_needs_repair_only(profile_id).await;
            let view = self.build_needs_repair_view(
                profile_id,
                None,
                None,
                ErrorCode::ProfileNeedsRepair,
                vec![RecoveryDiagnosticCode::AmbiguousCommitState],
            );
            self.emit_recovery_view(view.clone());
            return Ok(Some(view));
        }

        let Some((tx, ops)) = valid_items.pop() else {
            return self.handle_no_active_journal(profile).await;
        };

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryDecision)?;

        let migration = store.get_transaction_migration(tx.id).await?;
        let observed = self
            .inspect_actual_tx_state(profile_id, &tx, &ops, migration.is_some())
            .await?;
        let decision =
            self.evaluate_recovery_decision(&profile, &tx, &ops, migration.as_ref(), &observed);

        let view = match decision {
            RecoveryDecision::CleanupCompleted => {
                self.execute_cleanup_completed(&profile, &tx).await?
            }
            RecoveryDecision::RollForward => {
                self.execute_rollforward_recovery(&profile, &tx, &ops, migration.as_ref())
                    .await?
            }
            RecoveryDecision::Rollback {
                restore_lockfile,
                restore_ops,
                remove_targets,
            } => {
                self.execute_rollback_recovery(
                    &profile,
                    &tx,
                    &ops,
                    migration.is_some(),
                    restore_lockfile,
                    &restore_ops,
                    &remove_targets,
                )
                .await?
            }
            RecoveryDecision::NeedsRepair(diagnostics) => {
                let err_code =
                    if diagnostics.contains(&RecoveryDiagnosticCode::UnsafeFilesystemRedirect) {
                        ErrorCode::PathInvalid
                    } else if diagnostics.contains(&RecoveryDiagnosticCode::InsufficientDiskSpace) {
                        ErrorCode::DiskFull
                    } else {
                        ErrorCode::ProfileNeedsRepair
                    };
                let _ = store
                    .mark_needs_repair(tx.id, profile_id, err_code, None)
                    .await;
                self.build_needs_repair_view(
                    profile_id,
                    Some(tx.id),
                    Some(tx.commit_stage),
                    err_code,
                    diagnostics,
                )
            }
        };

        self.emit_recovery_view(view.clone());
        let _ = OP;
        Ok(Some(view))
    }

    async fn handle_no_active_journal(
        &self,
        profile: Profile,
    ) -> Result<Option<ProfileRecoveryView>, AppError> {
        let store = self.0.storage.install();
        let profile_id = profile.id;

        if profile.state == ProfileState::Installing {
            let _ = store.mark_profile_needs_repair_only(profile_id).await;
            let view = self.build_needs_repair_view(
                profile_id,
                None,
                None,
                ErrorCode::ProfileNeedsRepair,
                vec![RecoveryDiagnosticCode::OrphanInstallingState],
            );
            self.emit_recovery_view(view.clone());
            return Ok(Some(view));
        }

        let paths = self.0.storage.paths().clone();
        let dirs_res = tauri::async_runtime::spawn_blocking(move || {
            paths.list_profile_install_tx_dirs(profile_id)
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "list_tx_dirs"))?;

        let dirs = match dirs_res {
            Ok(d) => d,
            Err(err) if error_code_of(&err) == ErrorCode::PathInvalid => {
                let _ = store.mark_profile_needs_repair_only(profile_id).await;
                let view = self.build_needs_repair_view(
                    profile_id,
                    None,
                    None,
                    ErrorCode::PathInvalid,
                    vec![RecoveryDiagnosticCode::UnsafeFilesystemRedirect],
                );
                self.emit_recovery_view(view.clone());
                return Ok(Some(view));
            }
            Err(err) => return Err(err),
        };

        let mut cleaned_any = false;
        if profile.state != ProfileState::NeedsRepair {
            for dir_name in dirs {
                let Ok(tx_id) = InstallTransactionId::parse_str(&dir_name) else {
                    continue;
                };
                if let Ok(Some(state)) = store.get_tx_terminal_status(tx_id).await
                    && matches!(
                        state,
                        InstallTransactionState::Completed
                            | InstallTransactionState::RolledBack
                            | InstallTransactionState::Cancelled
                            | InstallTransactionState::Failed
                    )
                {
                    let paths = self.0.storage.paths().clone();
                    let name_clone = dir_name.clone();
                    if tauri::async_runtime::spawn_blocking(move || {
                        paths.remove_tx_dir_by_name(profile_id, &name_clone)
                    })
                    .await
                    .is_ok_and(|r| r.is_ok())
                    {
                        cleaned_any = true;
                    }
                }
            }
        }

        if profile.state == ProfileState::NeedsRepair {
            let view = self.build_needs_repair_view(
                profile_id,
                None,
                None,
                ErrorCode::ProfileNeedsRepair,
                vec![RecoveryDiagnosticCode::AmbiguousCommitState],
            );
            self.emit_recovery_view(view.clone());
            return Ok(Some(view));
        }

        if cleaned_any {
            let view = ProfileRecoveryView {
                profile_id,
                transaction_id: None,
                status: ProfileRecoveryStatus::Recovered,
                phase: InstallPhase::Recovered,
                profile_state: profile.state,
                commit_stage: None,
                outcome: Some(RecoveryOutcomeKind::CleanedOrphanArtifacts),
                lock_reason: None,
                progress: InstallProgress::indeterminate(InstallPhase::Recovered, 1, 1, 0, None),
                diagnostics: Vec::new(),
                failure: None,
                updated_at: now_utc_iso(),
            };
            self.emit_recovery_view(view.clone());
            return Ok(Some(view));
        }

        Ok(None)
    }

    async fn inspect_actual_tx_state(
        &self,
        profile_id: ProfileId,
        tx: &InstallTransactionRecord,
        ops: &[InstallOpRecord],
        is_migration: bool,
    ) -> Result<ObservedTxState, AppError> {
        let paths = self.0.storage.paths().clone();
        let tx_id = tx.id;
        let finalized = tx.commit_stage == CommitStage::Finalized;
        let had_prev_lock = tx.lockfile_had_previous;
        let lock_bak_sha = tx.lockfile_backup_sha256.clone();
        let lock_bak_rel = tx.lockfile_backup_rel_path.clone();
        let ops_owned = ops.to_vec();

        tauri::async_runtime::spawn_blocking(move || {
            if let Err(err) = paths.verify_profile_dir(profile_id) {
                let unsafe_redirect = error_code_of(&err) == ErrorCode::PathInvalid;
                return Ok(ObservedTxState {
                    profile_dir_unsafe: unsafe_redirect,
                    lockfile: ObservedLockfile::Missing,
                    lockfile_backup: ObservedLockfileBackup::NotExpected,
                    ops: Vec::new(),
                });
            }

            let lockfile = match paths.read_profile_lockfile_bytes(profile_id) {
                Ok(LockfileReadBytes::Missing) => ObservedLockfile::Missing,
                Ok(LockfileReadBytes::Loaded { bytes, .. }) => match std::str::from_utf8(&bytes) {
                    Ok(raw) => match parse_lockfile_str(raw, profile_id) {
                        LockfileLoadOutcome::Valid(lf) => ObservedLockfile::Valid(lf),
                        LockfileLoadOutcome::UnsupportedVersion { .. } => {
                            ObservedLockfile::UnsupportedVersion
                        }
                        _ => ObservedLockfile::Corrupted,
                    },
                    Err(_) => ObservedLockfile::Corrupted,
                },
                Ok(LockfileReadBytes::TooLarge | LockfileReadBytes::ConcurrentChange) => {
                    ObservedLockfile::Corrupted
                }
                Err(err) if error_code_of(&err) == ErrorCode::PathInvalid => {
                    ObservedLockfile::UnsafeRedirect
                }
                Err(_) => ObservedLockfile::Corrupted,
            };

            let lockfile_backup = if !had_prev_lock {
                ObservedLockfileBackup::NotExpected
            } else if lock_bak_rel.as_deref() != Some("backup/lockfile.json.bak")
                || lock_bak_sha.is_none()
            {
                ObservedLockfileBackup::Corrupted
            } else {
                match paths.read_tx_lockfile_backup_bytes(profile_id, tx_id) {
                    Ok(None) => ObservedLockfileBackup::Missing,
                    Ok(Some((bytes, actual_sha))) => {
                        let expected_sha = lock_bak_sha.as_deref().unwrap_or("");
                        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                            ObservedLockfileBackup::Corrupted
                        } else if let Ok(raw) = std::str::from_utf8(&bytes)
                            && let LockfileLoadOutcome::Valid(lf) =
                                parse_lockfile_str(raw, profile_id)
                        {
                            ObservedLockfileBackup::Verified(lf)
                        } else {
                            ObservedLockfileBackup::Corrupted
                        }
                    }
                    Err(err) if error_code_of(&err) == ErrorCode::PathInvalid => {
                        ObservedLockfileBackup::UnsafeRedirect
                    }
                    Err(_) => ObservedLockfileBackup::Corrupted,
                }
            };

            let mut observed_ops = Vec::with_capacity(ops_owned.len());
            for op in &ops_owned {
                let source_file = op
                    .source_rel_path
                    .as_deref()
                    .map(|rel| inspect_game_rel(&paths, profile_id, rel));
                let target_file = match op.target_rel_path.as_deref() {
                    None => None,
                    Some(rel) if Some(rel) == op.source_rel_path.as_deref() => source_file.clone(),
                    Some(rel) => Some(inspect_game_rel(&paths, profile_id, rel)),
                };
                let backup_file = if !op.action_kind.needs_backup() {
                    ObservedBackupFile::NotNeeded
                } else {
                    match (op.backup_rel_path.as_deref(), op.backup_sha256.as_deref()) {
                        (Some(bak_rel), Some(exp_sha)) => {
                            match paths.inspect_tx_backup_file(profile_id, tx_id, bak_rel) {
                                Ok(InspectedFileState::Missing) => ObservedBackupFile::Missing,
                                Ok(InspectedFileState::Present {
                                    size_bytes, sha256, ..
                                }) => {
                                    let size_ok = op
                                        .backup_size
                                        .is_none_or(|expected| expected == size_bytes);
                                    if size_ok && sha256.eq_ignore_ascii_case(exp_sha) {
                                        ObservedBackupFile::Verified { size_bytes }
                                    } else {
                                        ObservedBackupFile::Corrupted
                                    }
                                }
                                Err(err) if error_code_of(&err) == ErrorCode::PathInvalid => {
                                    ObservedBackupFile::UnsafeRedirect
                                }
                                Err(_) => ObservedBackupFile::Corrupted,
                            }
                        }
                        _ => ObservedBackupFile::Missing,
                    }
                };
                let (staged_present, staged_unsafe) = match op.staged_rel_path.as_deref() {
                    None => (false, false),
                    Some(rel) => match paths.inspect_tx_staged_file(profile_id, tx_id, rel) {
                        Ok(InspectedFileState::Present { .. }) => (true, false),
                        Ok(InspectedFileState::Missing) => (false, false),
                        Err(err) if error_code_of(&err) == ErrorCode::PathInvalid => (false, true),
                        Err(_) => (false, false),
                    },
                };

                let local_conflict = !is_migration
                    && op.is_local_content()
                    && !finalized
                    && (matches!(target_file, Some(ObservedGameFile::Present { .. }))
                        && op.target_rel_path.as_deref().is_some_and(|target| {
                            !matches!(paths.owns_local_target(profile_id, tx_id, target), Ok(true))
                        })
                        || staged_present
                            && op.backup_sha256.as_deref().is_some_and(|expected| {
                                !matches!(
                                    paths.verify_local_quarantine(profile_id, tx_id, expected),
                                    Ok(true)
                                )
                            }));

                observed_ops.push(ObservedOp {
                    source_file,
                    target_file,
                    backup_file,
                    staged_present,
                    staged_unsafe,
                    local_conflict,
                });
            }

            Ok(ObservedTxState {
                profile_dir_unsafe: false,
                lockfile,
                lockfile_backup,
                ops: observed_ops,
            })
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "inspect_recovery_state"))?
    }

    fn evaluate_recovery_decision(
        &self,
        profile: &Profile,
        tx: &InstallTransactionRecord,
        ops: &[InstallOpRecord],
        migration: Option<&TransactionMigrationRecord>,
        observed: &ObservedTxState,
    ) -> RecoveryDecision {
        let mut diagnostics = Vec::new();
        if observed.profile_dir_unsafe {
            diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
        }
        if matches!(observed.lockfile, ObservedLockfile::UnsafeRedirect)
            || matches!(
                observed.lockfile_backup,
                ObservedLockfileBackup::UnsafeRedirect
            )
        {
            diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
        }
        for obs in &observed.ops {
            if obs.local_conflict {
                diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
            }
            if matches!(obs.source_file, Some(ObservedGameFile::UnsafeRedirect))
                || matches!(obs.target_file, Some(ObservedGameFile::UnsafeRedirect))
                || matches!(obs.backup_file, ObservedBackupFile::UnsafeRedirect)
                || obs.staged_unsafe
            {
                diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
            }
        }
        if !diagnostics.is_empty() {
            diagnostics.dedup();
            return RecoveryDecision::NeedsRepair(diagnostics);
        }

        // Case 1: Already finalized transaction with leftover temp dirs.
        if tx.state == InstallTransactionState::Completed
            && tx.commit_stage == CommitStage::Finalized
        {
            let env_matches = migration.is_none_or(|mig| {
                profile.game_version == mig.target_game_version
                    && profile.loader == mig.target_loader
                    && profile.loader_version == mig.target_loader_version
            });
            if profile.revision == tx.target_revision
                && profile.state == ProfileState::Ready
                && env_matches
                && verify_target_consistency(tx, ops, migration, observed).is_empty()
            {
                return RecoveryDecision::CleanupCompleted;
            }
            let diags = verify_target_consistency(tx, ops, migration, observed);
            return RecoveryDecision::NeedsRepair(if diags.is_empty() {
                vec![RecoveryDiagnosticCode::AmbiguousCommitState]
            } else {
                diags
            });
        }

        // Case 2: Commit boundary reached/crossed (`SqliteCommitted`, `LockfileCommitted`,
        // or `FsApplied` where `lockfile.json` already holds `target_revision`).
        let lockfile_is_target = matches!(
            &observed.lockfile,
            ObservedLockfile::Valid(lf) if lf.profile_revision == tx.target_revision
        );
        if tx.commit_stage == CommitStage::SqliteCommitted
            || (tx.commit_stage == CommitStage::LockfileCommitted && lockfile_is_target)
            || (tx.commit_stage == CommitStage::FsApplied && lockfile_is_target)
            || (profile.revision == tx.target_revision
                && matches!(
                    tx.commit_stage,
                    CommitStage::LockfileCommitted
                        | CommitStage::SqliteCommitted
                        | CommitStage::Finalized
                ))
        {
            let diags = verify_target_consistency(tx, ops, migration, observed);
            if diags.is_empty()
                && (profile.revision == tx.target_revision
                    || (profile.revision == tx.source_revision
                        && matches!(
                            profile.state,
                            ProfileState::Installing | ProfileState::NeedsRepair
                        )))
            {
                return RecoveryDecision::RollForward;
            }
            return RecoveryDecision::NeedsRepair(if diags.is_empty() {
                vec![RecoveryDiagnosticCode::AmbiguousCommitState]
            } else {
                diags
            });
        }

        // Case 3: Before commit irreversibility — determine if safe deterministic rollback is possible.
        self.evaluate_rollback_safety(profile, tx, ops, observed)
    }

    fn evaluate_rollback_safety(
        &self,
        profile: &Profile,
        tx: &InstallTransactionRecord,
        ops: &[InstallOpRecord],
        observed: &ObservedTxState,
    ) -> RecoveryDecision {
        let mut diagnostics = Vec::new();
        let mut restore_lockfile = false;
        let mut restore_bytes_needed = 0u64;

        if profile.revision != tx.source_revision {
            diagnostics.push(RecoveryDiagnosticCode::AmbiguousCommitState);
            return RecoveryDecision::NeedsRepair(diagnostics);
        }

        // Verify lockfile state and backup integrity.
        match &observed.lockfile {
            ObservedLockfile::Missing => {
                if tx.lockfile_had_previous {
                    match &observed.lockfile_backup {
                        ObservedLockfileBackup::Verified(_) => {
                            restore_lockfile = true;
                            restore_bytes_needed = restore_bytes_needed
                                .saturating_add(self.0.config.lockfile_reserve_bytes);
                        }
                        ObservedLockfileBackup::Missing => {
                            diagnostics.push(RecoveryDiagnosticCode::MissingLockfileBackup);
                        }
                        _ => diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfileBackup),
                    }
                }
            }
            ObservedLockfile::Valid(lf) => {
                if lf.profile_revision == tx.source_revision {
                    if tx.lockfile_had_previous
                        && let ObservedLockfileBackup::Verified(bak_lf) = &observed.lockfile_backup
                        && bak_lf != lf
                    {
                        diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
                    }
                } else if lf.profile_revision == tx.target_revision {
                    // Only expected if commit/rollback was interrupted around lockfile publish.
                    if tx.commit_stage == CommitStage::NotStarted
                        && tx.state != InstallTransactionState::RollingBack
                        && tx.state != InstallTransactionState::Committing
                    {
                        diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
                    } else if tx.lockfile_had_previous {
                        match &observed.lockfile_backup {
                            ObservedLockfileBackup::Verified(_) => {
                                restore_lockfile = true;
                                restore_bytes_needed = restore_bytes_needed
                                    .saturating_add(self.0.config.lockfile_reserve_bytes);
                            }
                            ObservedLockfileBackup::Missing => {
                                diagnostics.push(RecoveryDiagnosticCode::MissingLockfileBackup);
                            }
                            _ => diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfileBackup),
                        }
                    } else {
                        restore_lockfile = true;
                    }
                } else {
                    diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
                }
            }
            ObservedLockfile::Corrupted | ObservedLockfile::UnsupportedVersion => {
                diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfile);
            }
            ObservedLockfile::UnsafeRedirect => {
                diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
            }
        }

        if !diagnostics.is_empty() {
            return RecoveryDecision::NeedsRepair(diagnostics);
        }

        let mut restore_ops = Vec::new();
        let mut remove_targets = Vec::new();

        for (op, obs) in ops.iter().zip(observed.ops.iter()) {
            if !op.action_kind.mutates_disk() {
                continue;
            }
            let same_path = op.source_rel_path.is_some()
                && op.source_rel_path.as_deref() == op.target_rel_path.as_deref();

            if same_path {
                match (&obs.source_file, &obs.backup_file) {
                    (Some(ObservedGameFile::Present { sha256, .. }), backup) => {
                        let matches_backup = op
                            .backup_sha256
                            .as_deref()
                            .is_some_and(|b| b.eq_ignore_ascii_case(sha256));
                        let matches_target = op
                            .actual_sha256
                            .as_deref()
                            .is_some_and(|t| t.eq_ignore_ascii_case(sha256));
                        if matches_backup {
                            // Already matches original file.
                        } else if matches_target {
                            match backup {
                                ObservedBackupFile::Verified { size_bytes, .. } => {
                                    restore_ops.push(op.op_index);
                                    restore_bytes_needed =
                                        restore_bytes_needed.saturating_add(*size_bytes);
                                }
                                ObservedBackupFile::Missing => {
                                    diagnostics.push(RecoveryDiagnosticCode::MissingFileBackup);
                                }
                                _ => diagnostics.push(RecoveryDiagnosticCode::CorruptedFileBackup),
                            }
                        } else if op.backup_sha256.is_none()
                            && matches!(
                                op.op_state,
                                InstallOpState::Pending
                                    | InstallOpState::ArtifactReady
                                    | InstallOpState::Staged
                            )
                            && !matches!(tx.state, InstallTransactionState::Applying)
                        {
                            // Untouched before backup started.
                        } else {
                            diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
                        }
                    }
                    (Some(ObservedGameFile::Missing), backup) => match backup {
                        ObservedBackupFile::Verified { size_bytes, .. } => {
                            restore_ops.push(op.op_index);
                            restore_bytes_needed = restore_bytes_needed.saturating_add(*size_bytes);
                        }
                        ObservedBackupFile::Missing => {
                            diagnostics.push(RecoveryDiagnosticCode::MissingFileBackup);
                        }
                        _ => diagnostics.push(RecoveryDiagnosticCode::CorruptedFileBackup),
                    },
                    _ => {}
                }
                continue;
            }

            // Distinct target path (Install / Upgrade / Downgrade / Replace):
            if op.action_kind.needs_artifact()
                && let Some(ObservedGameFile::Present { sha256, .. }) = &obs.target_file
            {
                let could_have_applied = matches!(
                    op.op_state,
                    InstallOpState::BackedUp
                        | InstallOpState::Staged
                        | InstallOpState::Applied
                        | InstallOpState::RolledBack
                ) || obs.staged_present
                    || tx.state == InstallTransactionState::Applying
                    || tx.state == InstallTransactionState::RollingBack
                    || tx.state == InstallTransactionState::Committing
                    || (tx.state == InstallTransactionState::NeedsRepair
                        && op.actual_sha256.is_some());

                if !could_have_applied {
                    diagnostics.push(RecoveryDiagnosticCode::UnexpectedTargetFile);
                } else if op
                    .actual_sha256
                    .as_deref()
                    .is_some_and(|exp| exp.eq_ignore_ascii_case(sha256))
                {
                    remove_targets.push(op.op_index);
                } else {
                    diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
                }
            }

            // Distinct source path (Upgrade / Downgrade / Replace / Remove):
            if op.action_kind.needs_backup() {
                match (&obs.source_file, &obs.backup_file) {
                    (Some(ObservedGameFile::Present { sha256, .. }), _) => {
                        if let Some(exp_bak) = op.backup_sha256.as_deref() {
                            if !exp_bak.eq_ignore_ascii_case(sha256) {
                                diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
                            }
                        } else if matches!(
                            op.op_state,
                            InstallOpState::Applied | InstallOpState::RolledBack
                        ) {
                            diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
                        }
                    }
                    (Some(ObservedGameFile::Missing), backup) => match backup {
                        ObservedBackupFile::Verified { size_bytes, .. } => {
                            restore_ops.push(op.op_index);
                            restore_bytes_needed = restore_bytes_needed.saturating_add(*size_bytes);
                        }
                        ObservedBackupFile::Missing => {
                            diagnostics.push(RecoveryDiagnosticCode::MissingFileBackup);
                        }
                        _ => diagnostics.push(RecoveryDiagnosticCode::CorruptedFileBackup),
                    },
                    _ => {}
                }
            }
        }

        if !diagnostics.is_empty() {
            diagnostics.dedup();
            return RecoveryDecision::NeedsRepair(diagnostics);
        }

        if restore_bytes_needed > 0
            && let Ok(avail) = self.0.disk_checker.available_bytes(self.0.storage.paths())
            && avail < restore_bytes_needed
        {
            return RecoveryDecision::NeedsRepair(vec![
                RecoveryDiagnosticCode::InsufficientDiskSpace,
            ]);
        }

        RecoveryDecision::Rollback {
            restore_lockfile,
            restore_ops,
            remove_targets,
        }
    }

    async fn execute_cleanup_completed(
        &self,
        profile: &Profile,
        tx: &InstallTransactionRecord,
    ) -> Result<ProfileRecoveryView, AppError> {
        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryCleanup)?;

        let paths = self.0.storage.paths().clone();
        let pid = profile.id;
        let tx_id = tx.id;
        let _ =
            tauri::async_runtime::spawn_blocking(move || paths.cleanup_install_tx_dirs(pid, tx_id))
                .await;

        Ok(ProfileRecoveryView {
            profile_id: pid,
            transaction_id: Some(tx_id),
            status: ProfileRecoveryStatus::Recovered,
            phase: InstallPhase::Recovered,
            profile_state: profile.state,
            commit_stage: Some(tx.commit_stage),
            outcome: Some(RecoveryOutcomeKind::CleanedOrphanArtifacts),
            lock_reason: None,
            progress: InstallProgress::indeterminate(InstallPhase::Recovered, 1, 1, 0, None),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        })
    }

    async fn execute_rollforward_recovery(
        &self,
        profile: &Profile,
        tx: &InstallTransactionRecord,
        ops: &[InstallOpRecord],
        migration: Option<&TransactionMigrationRecord>,
    ) -> Result<ProfileRecoveryView, AppError> {
        let store = self.0.storage.install();
        let pid = profile.id;
        let tx_id = tx.id;

        self.emit_recovery_view(ProfileRecoveryView {
            profile_id: pid,
            transaction_id: Some(tx_id),
            status: ProfileRecoveryStatus::FinalizingCommit,
            phase: InstallPhase::FinalizingCommit,
            profile_state: profile.state,
            commit_stage: Some(tx.commit_stage),
            outcome: None,
            lock_reason: Some(ProfileLockReason::FinalizingCommit),
            progress: InstallProgress::indeterminate(InstallPhase::FinalizingCommit, 0, 2, 0, None),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        });

        if tx.state != InstallTransactionState::Committing {
            store
                .begin_recovery_for_transaction(
                    tx_id,
                    pid,
                    InstallTransactionState::Committing,
                    false,
                )
                .await?;
        }

        #[cfg(test)]
        if let Err(err) = self
            .0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryRollForwardCommit)
        {
            let code = error_code_of(&err);
            let _ = store.mark_needs_repair(tx_id, pid, code, None).await;
            return Err(err);
        }

        if let Err(err) = store
            .commit_profile_and_journal_from_recovery(
                tx_id,
                pid,
                tx.source_revision,
                tx.target_revision,
            )
            .await
        {
            let code = error_code_of(&err);
            let _ = store.mark_needs_repair(tx_id, pid, code, None).await;
            return Err(err);
        }

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryRollForwardFinalize)?;

        // Re-verify complete consistency BEFORE finalizing `completed` and removing backups/staging.
        let post_profile = self.0.storage.profiles().get(pid.as_uuid()).await?;
        let post_obs = self
            .inspect_actual_tx_state(pid, tx, ops, migration.is_some())
            .await?;
        let post_diags = verify_target_consistency(tx, ops, migration, &post_obs);
        let env_matches = migration.is_none_or(|mig| {
            post_profile.game_version == mig.target_game_version
                && post_profile.loader == mig.target_loader
                && post_profile.loader_version == mig.target_loader_version
        });
        if post_profile.revision != tx.target_revision
            || post_profile.state != ProfileState::Ready
            || !env_matches
            || !post_diags.is_empty()
        {
            let _ = store
                .mark_needs_repair(tx_id, pid, ErrorCode::ProfileNeedsRepair, None)
                .await;
            return Ok(self.build_needs_repair_view(
                pid,
                Some(tx_id),
                Some(tx.commit_stage),
                ErrorCode::ProfileNeedsRepair,
                if post_diags.is_empty() {
                    vec![RecoveryDiagnosticCode::AmbiguousCommitState]
                } else {
                    post_diags
                },
            ));
        }

        let finalized = store.finalize_completed(tx_id).await?;

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryCleanup)?;

        let paths = self.0.storage.paths().clone();
        let _ =
            tauri::async_runtime::spawn_blocking(move || paths.cleanup_install_tx_dirs(pid, tx_id))
                .await;

        let dl_ids: Vec<DownloadId> = ops.iter().filter_map(|o| o.download_id).collect();
        let _ = self
            .0
            .downloads
            .cleanup_aborted_install_downloads(&dl_ids, tx.job_id)
            .await;

        Ok(ProfileRecoveryView {
            profile_id: pid,
            transaction_id: Some(tx_id),
            status: ProfileRecoveryStatus::Recovered,
            phase: InstallPhase::Recovered,
            profile_state: post_profile.state,
            commit_stage: Some(finalized.commit_stage),
            outcome: Some(RecoveryOutcomeKind::RolledForward),
            lock_reason: None,
            progress: InstallProgress::indeterminate(InstallPhase::Recovered, 2, 2, 0, None),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_rollback_recovery(
        &self,
        profile: &Profile,
        tx: &InstallTransactionRecord,
        ops: &[InstallOpRecord],
        is_migration: bool,
        restore_lockfile: bool,
        restore_ops: &[usize],
        remove_targets: &[usize],
    ) -> Result<ProfileRecoveryView, AppError> {
        const OP: &str = "recovery_rollback";
        let store = self.0.storage.install();
        let pid = profile.id;
        let tx_id = tx.id;
        let restore_set: BTreeSet<usize> = restore_ops.iter().copied().collect();
        let remove_set: BTreeSet<usize> = remove_targets.iter().copied().collect();

        let dl_ids: Vec<DownloadId> = ops.iter().filter_map(|o| o.download_id).collect();
        let _ = self
            .0
            .downloads
            .cleanup_aborted_install_downloads(&dl_ids, tx.job_id)
            .await;

        let mutating_count = ops.iter().filter(|o| o.action_kind.mutates_disk()).count();
        self.emit_recovery_view(ProfileRecoveryView {
            profile_id: pid,
            transaction_id: Some(tx_id),
            status: ProfileRecoveryStatus::RollingBack,
            phase: InstallPhase::RollingBack,
            profile_state: profile.state,
            commit_stage: Some(tx.commit_stage),
            outcome: None,
            lock_reason: Some(ProfileLockReason::RollingBack),
            progress: InstallProgress::indeterminate(
                InstallPhase::RollingBack,
                0,
                mutating_count.max(1),
                0,
                None,
            ),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        });

        let needs_installing_guard = tx.state == InstallTransactionState::NeedsRepair
            || profile.state == ProfileState::NeedsRepair;
        store
            .begin_recovery_for_transaction(
                tx_id,
                pid,
                InstallTransactionState::RollingBack,
                needs_installing_guard,
            )
            .await?;

        if restore_lockfile {
            let paths = self.0.storage.paths().clone();
            let had_prev = tx.lockfile_had_previous;
            let lb_rel = tx.lockfile_backup_rel_path.clone();
            let lb_sha = tx.lockfile_backup_sha256.clone();
            if let Err(err) = tauri::async_runtime::spawn_blocking(move || {
                paths.restore_profile_lockfile(
                    pid,
                    tx_id,
                    had_prev,
                    lb_rel.as_deref(),
                    lb_sha.as_deref(),
                )
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))
            .and_then(|r| r)
            {
                return self.escalate_recovery_failure(pid, tx, err).await;
            }
        }

        #[cfg(test)]
        if let Err(err) = self
            .0
            .fault_injector
            .check(FaultPoint::AfterRecoveryLockfileRestore)
        {
            return self.escalate_recovery_failure(pid, tx, err).await;
        }

        let mut step = 0usize;
        for op in ops.iter().rev() {
            if !op.action_kind.mutates_disk() {
                continue;
            }
            let same_path = op.source_rel_path.is_some()
                && op.source_rel_path.as_deref() == op.target_rel_path.as_deref();

            if !same_path
                && remove_set.contains(&op.op_index)
                && let Some(ref target_rel) = op.target_rel_path
            {
                let paths = self.0.storage.paths().clone();
                let target_clone = target_rel.clone();
                let exp_sha = op.actual_sha256.clone();
                let local = op.is_local_content();
                if let Err(err) = tauri::async_runtime::spawn_blocking(move || {
                    if local {
                        let hash = exp_sha
                            .as_deref()
                            .ok_or_else(|| AppError::new(ErrorCode::HashMismatch, OP))?;
                        return paths.remove_owned_local_target(pid, tx_id, &target_clone, hash);
                    }
                    paths.remove_game_file_if_exists_for_rollback(
                        pid,
                        &target_clone,
                        exp_sha.as_deref(),
                        true,
                    )
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))
                .and_then(|r| r)
                {
                    return self.escalate_recovery_failure(pid, tx, err).await;
                }
            }

            if restore_set.contains(&op.op_index)
                && let (Some(backup_rel), Some(backup_sha), Some(source_rel)) = (
                    op.backup_rel_path.clone(),
                    op.backup_sha256.clone(),
                    op.source_rel_path.clone(),
                )
            {
                let paths = self.0.storage.paths().clone();
                let local = op.is_local_content();
                if let Err(err) = tauri::async_runtime::spawn_blocking(move || {
                    if local {
                        return paths.restore_local_backup(
                            pid,
                            tx_id,
                            &backup_rel,
                            &backup_sha,
                            &source_rel,
                        );
                    }
                    paths.restore_backup_to_game(pid, tx_id, &backup_rel, &backup_sha, &source_rel)
                })
                .await
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))
                .and_then(|r| r)
                {
                    return self.escalate_recovery_failure(pid, tx, err).await;
                }
            }

            let _ = store
                .record_op_state_recovery(tx_id, op.op_index, InstallOpState::RolledBack)
                .await;
            step += 1;

            self.emit_recovery_view(ProfileRecoveryView {
                profile_id: pid,
                transaction_id: Some(tx_id),
                status: ProfileRecoveryStatus::RollingBack,
                phase: InstallPhase::RollingBack,
                profile_state: profile.state,
                commit_stage: Some(tx.commit_stage),
                outcome: None,
                lock_reason: Some(ProfileLockReason::RollingBack),
                progress: InstallProgress::indeterminate(
                    InstallPhase::RollingBack,
                    step,
                    mutating_count.max(1),
                    0,
                    op.source_rel_path
                        .clone()
                        .or_else(|| op.target_rel_path.clone()),
                ),
                diagnostics: Vec::new(),
                failure: None,
                updated_at: now_utc_iso(),
            });

            #[cfg(test)]
            if let Err(err) = self
                .0
                .fault_injector
                .check(FaultPoint::DuringRecoveryRollbackOp(op.op_index))
            {
                return self.escalate_recovery_failure(pid, tx, err).await;
            }
        }

        // Re-verify pre-transaction FS + lockfile consistency before finalizing rollback!
        let post_obs = self
            .inspect_actual_tx_state(pid, tx, ops, is_migration)
            .await?;
        let post_diags = verify_source_consistency(tx, ops, &post_obs);
        if !post_diags.is_empty() {
            let _ = store
                .mark_needs_repair(tx_id, pid, ErrorCode::ProfileNeedsRepair, None)
                .await;
            return Ok(self.build_needs_repair_view(
                pid,
                Some(tx_id),
                Some(tx.commit_stage),
                ErrorCode::ProfileNeedsRepair,
                post_diags,
            ));
        }

        #[cfg(test)]
        if let Err(err) = self
            .0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryRollbackFinalize)
        {
            return self.escalate_recovery_failure(pid, tx, err).await;
        }

        let err_detail = tx
            .error_code
            .map(|c| (c, tx.blocked_reason.as_ref()))
            .or(Some((ErrorCode::JobInterrupted, None)));
        let finalized = store
            .finalize_rollback_recovery(
                tx_id,
                pid,
                tx.source_revision,
                tx.source_profile_state,
                err_detail,
            )
            .await?;

        #[cfg(test)]
        self.0
            .fault_injector
            .check(FaultPoint::BeforeRecoveryCleanup)?;

        // Clean up staging and backup ONLY AFTER durable SQLite finalization.
        let paths = self.0.storage.paths().clone();
        let _ =
            tauri::async_runtime::spawn_blocking(move || paths.cleanup_install_tx_dirs(pid, tx_id))
                .await;

        let post_profile = self.0.storage.profiles().get(pid.as_uuid()).await?;
        Ok(ProfileRecoveryView {
            profile_id: pid,
            transaction_id: Some(tx_id),
            status: ProfileRecoveryStatus::Recovered,
            phase: InstallPhase::Recovered,
            profile_state: post_profile.state,
            commit_stage: Some(finalized.commit_stage),
            outcome: Some(RecoveryOutcomeKind::RolledBack),
            lock_reason: None,
            progress: InstallProgress::indeterminate(
                InstallPhase::Recovered,
                mutating_count.max(1),
                mutating_count.max(1),
                0,
                None,
            ),
            diagnostics: Vec::new(),
            failure: None,
            updated_at: now_utc_iso(),
        })
    }

    async fn escalate_recovery_failure(
        &self,
        profile_id: ProfileId,
        tx: &InstallTransactionRecord,
        err: AppError,
    ) -> Result<ProfileRecoveryView, AppError> {
        let code = error_code_of(&err);
        let diag = if code == ErrorCode::DiskFull {
            RecoveryDiagnosticCode::InsufficientDiskSpace
        } else if code == ErrorCode::PathInvalid {
            RecoveryDiagnosticCode::UnsafeFilesystemRedirect
        } else if code == ErrorCode::HashMismatch {
            RecoveryDiagnosticCode::CorruptedFileBackup
        } else {
            RecoveryDiagnosticCode::StorageFailure
        };
        let _ = self
            .0
            .storage
            .install()
            .mark_needs_repair(tx.id, profile_id, code, None)
            .await;
        Ok(self.build_needs_repair_view(
            profile_id,
            Some(tx.id),
            Some(tx.commit_stage),
            code,
            vec![diag],
        ))
    }

    fn build_needs_repair_view(
        &self,
        profile_id: ProfileId,
        transaction_id: Option<InstallTransactionId>,
        commit_stage: Option<CommitStage>,
        code: ErrorCode,
        diagnostics: Vec<RecoveryDiagnosticCode>,
    ) -> ProfileRecoveryView {
        ProfileRecoveryView {
            profile_id,
            transaction_id,
            status: ProfileRecoveryStatus::NeedsRepair,
            phase: InstallPhase::NeedsRepair,
            profile_state: ProfileState::NeedsRepair,
            commit_stage,
            outcome: Some(RecoveryOutcomeKind::NeedsRepair),
            lock_reason: Some(ProfileLockReason::NeedsRepair),
            progress: InstallProgress::indeterminate(InstallPhase::NeedsRepair, 0, 1, 0, None),
            diagnostics,
            failure: Some(InstallFailureDetail {
                code,
                message_key: code.message_key().to_owned(),
                retryable: false,
                blocked_reason: Some(InstallBlockedReason::ProfileNeedsRepair),
            }),
            updated_at: now_utc_iso(),
        }
    }

    fn collect_active_in_memory_pins(&self) -> Vec<String> {
        let runtime = self.0.runtime.lock().unwrap();
        let mut pins = Vec::new();
        for tx_pins in runtime.active_pins.values() {
            pins.extend(tx_pins.iter().cloned());
        }
        pins
    }

    fn emit_recovery_view(&self, view: ProfileRecoveryView) {
        let summary = {
            let mut map = self.0.recovery_states.lock().unwrap();
            map.insert(view.profile_id, view.clone());
            let values: Vec<ProfileRecoveryView> = map.values().cloned().collect();
            RecoveryActivitySummary::from_views(&values)
        };
        let seq = self
            .0
            .recovery_sequence
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let _ = self.0.recovery_events.send(RecoveryChangedEvent {
            schema_version: 1,
            sequence: seq,
            timestamp: ts,
            entity_id: view.profile_id,
            profile: view,
            summary,
        });
    }
}

fn inspect_game_rel(
    paths: &crate::app_paths::AppPaths,
    profile_id: ProfileId,
    rel: &str,
) -> ObservedGameFile {
    match paths.inspect_profile_game_file(profile_id, rel) {
        Ok(InspectedFileState::Missing) => ObservedGameFile::Missing,
        Ok(InspectedFileState::Present {
            size_bytes, sha256, ..
        }) => ObservedGameFile::Present { sha256, size_bytes },
        Err(_) => ObservedGameFile::UnsafeRedirect,
    }
}

fn verify_target_consistency(
    tx: &InstallTransactionRecord,
    ops: &[InstallOpRecord],
    migration: Option<&TransactionMigrationRecord>,
    observed: &ObservedTxState,
) -> Vec<RecoveryDiagnosticCode> {
    let mut diagnostics = Vec::new();
    let lockfile = match &observed.lockfile {
        ObservedLockfile::Valid(lf) => {
            if lf.profile_revision != tx.target_revision {
                diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
            }
            if let Some(mig) = migration
                && (lf.game_version != mig.target_game_version
                    || lf.loader != mig.target_loader
                    || lf.loader_version != mig.target_loader_version)
            {
                diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
            }
            Some(lf)
        }
        ObservedLockfile::Missing => {
            diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfile);
            None
        }
        ObservedLockfile::Corrupted | ObservedLockfile::UnsupportedVersion => {
            diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfile);
            None
        }
        ObservedLockfile::UnsafeRedirect => {
            diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
            None
        }
    };

    let mut removed_entry_ids: BTreeSet<&str> = BTreeSet::new();
    for (op, obs) in ops.iter().zip(observed.ops.iter()) {
        if matches!(
            op.action_kind,
            InstallOpAction::Remove
                | InstallOpAction::Upgrade
                | InstallOpAction::Downgrade
                | InstallOpAction::Replace
        ) && !op.is_local_content()
            && let Some(ref eid) = op.installed_entry_id
        {
            removed_entry_ids.insert(eid.as_str());
        }

        if op.action_kind.needs_artifact() {
            match &obs.target_file {
                Some(ObservedGameFile::Present { sha256, size_bytes }) => {
                    let sha_ok = op
                        .actual_sha256
                        .as_deref()
                        .is_some_and(|exp| exp.eq_ignore_ascii_case(sha256));
                    let size_ok = op.actual_size.is_none_or(|exp| exp == *size_bytes);
                    if !sha_ok || !size_ok {
                        diagnostics.push(RecoveryDiagnosticCode::TargetFileHashMismatch);
                    }
                }
                Some(ObservedGameFile::Missing) => {
                    diagnostics.push(RecoveryDiagnosticCode::TargetFileHashMismatch);
                }
                Some(ObservedGameFile::UnsafeRedirect) => {
                    diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
                }
                None => diagnostics.push(RecoveryDiagnosticCode::TargetFileHashMismatch),
            }

            if let Some(lf) = lockfile {
                let target_rel = op.target_rel_path.as_deref().unwrap_or("");
                let exp_sha = op.actual_sha256.as_deref().unwrap_or("");
                let is_migration_disable = migration.is_some() && op.is_disable_toggle();
                let is_untracked_disable = is_migration_disable
                    && op.installed_origin
                        == Some(modhub::dependencies::resolver::preview::InstalledOrigin::Unknown);
                if !is_untracked_disable {
                    let has_entry = lf.entries.iter().any(|entry| {
                        entry.relative_path == target_rel
                            && entry
                                .hashes
                                .sha256
                                .as_deref()
                                .is_some_and(|h| h.eq_ignore_ascii_case(exp_sha))
                            && entry.project == op.target_project
                            && entry.version == op.target_version
                            && entry.file == op.target_file_id
                            && (!is_migration_disable || !entry.enabled)
                            && (!(op.is_local_content() || is_migration_disable)
                                || match op.installed_entry_id.as_deref() {
                                    Some(expected) => entry.entry_id == expected,
                                    None => {
                                        entry.origin
                                            == modhub::dependencies::resolver::preview::InstalledOrigin::Manual
                                    }
                                })
                    });
                    if !has_entry {
                        diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
                    }
                }
            }
        }

        if op.action_kind.needs_backup()
            && op.source_rel_path.as_deref() != op.target_rel_path.as_deref()
            && matches!(obs.source_file, Some(ObservedGameFile::Present { .. }))
        {
            diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
        }
    }

    if let Some(lf) = lockfile
        && lf
            .entries
            .iter()
            .any(|e| removed_entry_ids.contains(e.entry_id.as_str()))
    {
        diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
    }

    diagnostics.dedup();
    diagnostics
}

fn verify_source_consistency(
    tx: &InstallTransactionRecord,
    ops: &[InstallOpRecord],
    observed: &ObservedTxState,
) -> Vec<RecoveryDiagnosticCode> {
    let mut diagnostics = Vec::new();
    match &observed.lockfile {
        ObservedLockfile::Missing => {
            if tx.lockfile_had_previous {
                diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfile);
            }
        }
        ObservedLockfile::Valid(lf) => {
            if lf.profile_revision != tx.source_revision {
                diagnostics.push(RecoveryDiagnosticCode::LockfileRevisionMismatch);
            }
        }
        ObservedLockfile::Corrupted | ObservedLockfile::UnsupportedVersion => {
            diagnostics.push(RecoveryDiagnosticCode::CorruptedLockfile);
        }
        ObservedLockfile::UnsafeRedirect => {
            diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
        }
    }

    for (op, obs) in ops.iter().zip(observed.ops.iter()) {
        if !op.action_kind.mutates_disk() {
            continue;
        }
        let same_path = op.source_rel_path.is_some()
            && op.source_rel_path.as_deref() == op.target_rel_path.as_deref();
        if !same_path
            && op.action_kind.needs_artifact()
            && matches!(obs.target_file, Some(ObservedGameFile::Present { .. }))
        {
            diagnostics.push(RecoveryDiagnosticCode::UnexpectedTargetFile);
        }
        if op.action_kind.needs_backup() {
            match &obs.source_file {
                Some(ObservedGameFile::Present { sha256, .. }) => {
                    if let Some(exp_bak) = op.backup_sha256.as_deref()
                        && !exp_bak.eq_ignore_ascii_case(sha256)
                    {
                        diagnostics.push(RecoveryDiagnosticCode::ExternalFileModification);
                    }
                }
                Some(ObservedGameFile::Missing) => {
                    diagnostics.push(RecoveryDiagnosticCode::MissingFileBackup);
                }
                Some(ObservedGameFile::UnsafeRedirect) => {
                    diagnostics.push(RecoveryDiagnosticCode::UnsafeFilesystemRedirect);
                }
                None => {}
            }
        }
    }

    diagnostics.dedup();
    diagnostics
}
