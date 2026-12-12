use std::io::{Cursor, Read, Seek};

use modhub::{
    dependencies::compatibility::{self, Environment, State},
    dependencies::resolver::preview::{PlanStatus, ReverseDependencyCoverage},
    lockfile::{DISABLED_SUFFIX, is_safe_path_component},
    providers::{
        ContentProvider, SourceError,
        local::{LocalMetadataStatus, LocalProvider},
    },
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    app_paths::LockfileReadBytes,
    preview::{
        ChannelPolicyDto, PreviewPolicyInput, PreviewRequest, PreviewSelectionInput,
        RemovalRequestInput, execute_profile_preview_plan,
    },
};

pub(crate) const MAX_IMPORT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportLocalRequest {
    pub(crate) profile_id: Uuid,
    pub(crate) expected_revision: Uuid,
    pub(crate) filename: String,
    pub(crate) datapack_world: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ImportLocalResult {
    pub(crate) transaction: InstallTransactionView,
    pub(crate) content_kind: ContentKind,
    pub(crate) relative_path: String,
    pub(crate) title: String,
    pub(crate) compatibility: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivityRequest {
    pub(crate) profile_id: Uuid,
    pub(crate) entry_key: String,
    pub(crate) enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetActivityRequest {
    pub(crate) activity: ActivityRequest,
    pub(crate) expected_revision: Uuid,
    pub(crate) snapshot_fingerprint: String,
}

#[derive(Serialize)]
pub(crate) struct ActivityPreview {
    pub(crate) profile_revision: Uuid,
    pub(crate) snapshot_fingerprint: String,
    pub(crate) blocked_reason: Option<&'static str>,
    pub(crate) coverage: &'static str,
    pub(crate) affected_entries: Vec<String>,
}

impl InstallEngine {
    pub(crate) async fn preview_content_activity(
        &self,
        input: ActivityRequest,
        providers: &[Arc<dyn ContentProvider>],
        memberships: &[Membership],
    ) -> Result<ActivityPreview, AppError> {
        let cancel = self.0.shutdown.child_token();
        let resolved = self
            .0
            .storage
            .profile_snapshots()
            .scan_profile(input.profile_id, cancel.clone())
            .await?;
        self.assess_content_activity(&input, &resolved, providers, memberships, &cancel)
            .await
    }

    pub(crate) async fn set_content_activity(
        &self,
        input: SetActivityRequest,
        providers: &[Arc<dyn ContentProvider>],
        memberships: &[Membership],
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "set_content_activity";
        let _task = self.0.tracker.token();
        let cancel = self.0.shutdown.child_token();
        let profile_id = ProfileId::from_uuid(input.activity.profile_id)?;
        let _lock = self.0.storage.profile_locks().try_acquire(profile_id, OP)?;
        let profile = self.editable_profile(profile_id, OP).await?;
        if profile.revision != input.expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }
        let resolved = self
            .0
            .storage
            .profile_snapshots()
            .scan_profile(profile_id.as_uuid(), cancel.clone())
            .await?;
        if resolved.snapshot.state_fingerprint != input.snapshot_fingerprint {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        let assessment = self
            .assess_content_activity(&input.activity, &resolved, providers, memberships, &cancel)
            .await?;
        if assessment.blocked_reason.is_some() {
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }
        let installed = resolved
            .snapshot
            .entries
            .iter()
            .find(|entry| entry.key == input.activity.entry_key)
            .ok_or_else(|| AppError::invalid_request(OP))?
            .clone();
        let target = if input.activity.enabled {
            installed
                .relative_path
                .strip_suffix(DISABLED_SUFFIX)
                .ok_or_else(|| AppError::invalid_request(OP))?
                .to_owned()
        } else {
            format!("{}{DISABLED_SUFFIX}", installed.relative_path)
        };
        let paths = self.0.storage.paths().clone();
        let target_path = target.clone();
        let source_path = installed.relative_path.clone();
        let key = installed.key.clone();
        let expected_size = installed
            .size_bytes
            .ok_or_else(|| AppError::new(ErrorCode::PlanStale, OP))?;
        let reading_cancel = cancel.clone();
        let (mut entry, source, artifact) = tauri::async_runtime::spawn_blocking(move || {
            paths.check_game_target_safety_and_collision(profile_id, &target_path, None)?;
            let LockfileReadBytes::Loaded { bytes, .. } =
                paths.read_profile_lockfile_bytes(profile_id)?
            else {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            };
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| AppError::new(ErrorCode::InstallConflict, OP))?;
            let LockfileLoadOutcome::Valid(lockfile) = parse_lockfile_str(text, profile_id) else {
                return Err(AppError::new(ErrorCode::InstallConflict, OP));
            };
            let entry = lockfile
                .entries
                .into_iter()
                .find(|entry| entry.entry_id == key && entry.relative_path == source_path)
                .ok_or_else(|| AppError::new(ErrorCode::PlanStale, OP))?;
            let mut source = paths.open_profile_content_file(profile_id, &source_path)?;
            let (size_bytes, sha256, sha1, sha512) =
                compute_file_hashes_bounded(&mut source, expected_size, Some(&reading_cancel))?;
            Ok::<_, AppError>((
                entry,
                source,
                AcquiredArtifact {
                    download_id: None,
                    size_bytes,
                    sha256,
                    sha1,
                    sha512,
                    integrity_level: IntegrityLevel::LocalFingerprintOnly,
                },
            ))
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))??;
        if installed.actual_sha256.as_deref() != Some(&artifact.sha256)
            || installed.size_bytes != Some(artifact.size_bytes)
        {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        entry.relative_path = target.clone();
        entry.filename = target
            .rsplit('/')
            .next()
            .ok_or_else(|| AppError::invalid_request(OP))?
            .to_owned();
        entry.enabled = input.activity.enabled;
        let prepared = PreparedTransaction {
            tx_id: InstallTransactionId::generate(),
            source_revision: profile.revision,
            target_revision: Uuid::new_v4(),
            source_state: profile.state,
            profile,
            ops: vec![PlannedOpSpec {
                pin: PinMode::None,
                op_index: 0,
                action_kind: InstallOpAction::Replace,
                is_disable_toggle: false,
                content_kind: ContentKind::Mod,
                target: entry.selection(),
                target_file: None,
                target_version_number: entry.version_number.clone(),
                target_provenance: Some(entry.provenance.clone()),
                explicit: entry.explicit,
                source_rel_path: Some(installed.relative_path.clone()),
                target_rel_path: Some(target),
                expected_hashes: ExpectedHashes {
                    sha256: Some(artifact.sha256.clone()),
                    sha1: Some(artifact.sha1.clone()),
                    sha512: Some(artifact.sha512.clone()),
                },
                installed_entry: Some(installed),
            }],
            counts: InstallOpCounts {
                replace: 1,
                ..Default::default()
            },
            total_download_bytes: Some(0),
            backup_bytes: artifact.size_bytes,
            staging_bytes: artifact.size_bytes,
            lockfile_had_previous: false,
            lockfile_backup_rel_path: None,
            lockfile_backup_sha256: None,
            local_entry: Some(entry),
            migration: None,
            migration_backup_id: None,
        };
        self.apply_local_transaction(prepared, artifact, source, resolved, None, &cancel)
            .await
    }

    async fn assess_content_activity(
        &self,
        input: &ActivityRequest,
        resolved: &ResolvedProfileSnapshot,
        providers: &[Arc<dyn ContentProvider>],
        memberships: &[Membership],
        cancel: &CancellationToken,
    ) -> Result<ActivityPreview, AppError> {
        const OP: &str = "preview_content_activity";
        let mut result = ActivityPreview {
            profile_revision: resolved.profile.revision,
            snapshot_fingerprint: resolved.snapshot.state_fingerprint.clone(),
            blocked_reason: None,
            coverage: "unavailable",
            affected_entries: Vec::new(),
        };
        let entry = resolved
            .snapshot
            .entries
            .iter()
            .find(|entry| entry.key == input.entry_key)
            .ok_or_else(|| AppError::invalid_request(OP))?;
        result.blocked_reason = if !resolved.snapshot.complete || resolved.snapshot.stale {
            Some("stale_snapshot")
        } else if !matches!(
            resolved.profile.state,
            ProfileState::Draft | ProfileState::Ready
        ) {
            Some("profile_locked")
        } else if entry.content_kind != ContentKind::Mod
            || is_protected_entry(entry)
            || !entry.present_on_disk
        {
            Some("protected_file")
        } else if entry.enabled == input.enabled {
            Some("already_in_state")
        } else {
            None
        };
        if result.blocked_reason.is_some() {
            return Ok(result);
        }
        let (Some(project), Some(version), Some(file)) =
            (&entry.project, &entry.version, &entry.file)
        else {
            result.blocked_reason = Some("incomplete_dependency_evidence");
            return Ok(result);
        };
        let request = PreviewRequest {
            revision: Uuid::new_v4(),
            profile_id: Some(input.profile_id),
            game_version: resolved.profile.game_version.clone(),
            loader: profile_loader_to_provider_loader(resolved.profile.loader),
            loader_version: resolved.profile.loader_version.clone(),
            java_version: None,
            side: None,
            datapack_world: None,
            roots: if input.enabled {
                vec![PreviewSelectionInput {
                    project: project.clone(),
                    version: version.clone(),
                    file: Some(file.clone()),
                    kind: Some(ContentKind::Mod),
                }]
            } else {
                Vec::new()
            },
            removals: if input.enabled {
                Vec::new()
            } else {
                vec![RemovalRequestInput::ByKey {
                    key: entry.key.clone(),
                }]
            },
            policy: PreviewPolicyInput {
                channels: ChannelPolicyDto::IncludeAlpha,
                ..Default::default()
            },
            relationship_choices: Vec::new(),
            confirmations: Vec::new(),
        };
        let (plan, profile, _, _) = execute_profile_preview_plan(
            request,
            providers,
            memberships,
            Some(&self.0.storage),
            cancel.clone(),
        )
        .await?;
        if !profile.is_some_and(|snapshot| {
            snapshot.complete
                && !snapshot.stale
                && snapshot.state_fingerprint == result.snapshot_fingerprint
        }) {
            result.blocked_reason = Some("stale_snapshot");
            return Ok(result);
        }
        if input.enabled {
            let mut target_found = false;
            for action in plan.actions() {
                if matches!(action.kind, ReconciledActionKind::Keep) {
                    continue;
                }
                if matches!(action.kind, ReconciledActionKind::Install)
                    && action.target.as_ref().and_then(|item| item.file.as_ref()) == Some(file)
                {
                    target_found = true;
                } else {
                    result.blocked_reason = Some("required_changes");
                }
            }
            if !target_found || !plan.graph().is_complete() || plan.status() == PlanStatus::Blocked
            {
                result.blocked_reason = Some("incomplete_dependency_evidence");
            }
        } else {
            let action = plan.actions().iter().find(|action| {
                action
                    .installed
                    .as_ref()
                    .is_some_and(|item| item.key == entry.key)
            });
            if let Some(impact) = action.and_then(|action| action.reverse_impact.as_ref()) {
                result.coverage = match impact.coverage {
                    ReverseDependencyCoverage::Complete => "complete",
                    ReverseDependencyCoverage::Partial => "partial",
                    ReverseDependencyCoverage::Unavailable => "unavailable",
                };
                result.affected_entries = impact
                    .dependents
                    .iter()
                    .map(|dependent| dependent.installed_key.clone())
                    .collect();
                result.affected_entries.sort();
                result.affected_entries.dedup();
                if impact.has_breaking_dependents() {
                    result.blocked_reason = Some("required_dependents");
                } else if !impact.confirmed_no_dependents() {
                    result.blocked_reason = Some("incomplete_dependency_evidence");
                }
            } else {
                result.blocked_reason = Some("incomplete_dependency_evidence");
            }
        }
        Ok(result)
    }

    pub(crate) async fn import_local_content(
        &self,
        input: ImportLocalRequest,
        bytes: Vec<u8>,
    ) -> Result<ImportLocalResult, AppError> {
        const OP: &str = "import_local_content";
        let _task = self.0.tracker.token();
        if self.0.shutdown.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }
        if bytes.is_empty() || bytes.len() > MAX_IMPORT_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let filename = input.filename;
        if filename.len() > 255 || !is_safe_path_component(&filename) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        let profile_id = ProfileId::from_uuid(input.profile_id)?;
        let _lock = self.0.storage.profile_locks().try_acquire(profile_id, OP)?;
        let cancel = self.0.shutdown.child_token();
        let profile = self.editable_profile(profile_id, OP).await?;
        if profile.revision != input.expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let name = filename.clone();
        let inspection_cancel = cancel.clone();
        let (bytes, mut inspection) = tauri::async_runtime::spawn_blocking(move || {
            let inspection = LocalProvider::inspect_import(&name, &bytes, &inspection_cancel);
            (bytes, inspection)
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))?;
        let inspection = inspection.as_mut().map_err(|error| {
            let code = match error {
                SourceError::Cancelled => ErrorCode::ProviderCancelled,
                SourceError::LocalLimitExceeded => ErrorCode::LocalLimitExceeded,
                _ => ErrorCode::UnsafeArchive,
            };
            AppError::new(code, OP)
        })?;
        match inspection.metadata_status {
            LocalMetadataStatus::Parsed => {}
            LocalMetadataStatus::NoDescriptor => return Err(AppError::invalid_request(OP)),
            LocalMetadataStatus::MetadataLimitExceeded => {
                return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
            }
            LocalMetadataStatus::CorruptArchive | LocalMetadataStatus::UnsafeArchive => {
                return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
            }
        }
        let project = inspection
            .project
            .take()
            .ok_or_else(|| AppError::invalid_request(OP))?;
        let version = inspection
            .version
            .take()
            .ok_or_else(|| AppError::invalid_request(OP))?;
        let kinds = project.kinds.as_deref().unwrap_or_default();
        let [
            kind @ (ContentKind::Mod
            | ContentKind::ResourcePack
            | ContentKind::ShaderPack
            | ContentKind::DataPack),
        ] = kinds
        else {
            return Err(AppError::invalid_request(OP));
        };
        let extension = if *kind == ContentKind::Mod {
            ".jar"
        } else {
            ".zip"
        };
        if !filename.to_ascii_lowercase().ends_with(extension) {
            return Err(AppError::invalid_request(OP));
        }
        let world = if *kind == ContentKind::DataPack {
            Some(
                input
                    .datapack_world
                    .ok_or_else(|| AppError::invalid_request(OP))?,
            )
        } else if input.datapack_world.is_none() {
            None
        } else {
            return Err(AppError::invalid_request(OP));
        };
        let path = resolve_target_relative_path(kind, &filename, world.as_deref())
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
        let assessment = compatibility::assess(
            Subject::Version(version.id),
            &Environment {
                game_version: GameVersion(
                    ExternalKey::try_from(profile.game_version.clone())
                        .map_err(|_| AppError::invalid_request(OP))?,
                ),
                loader: profile_loader_to_provider_loader(profile.loader),
                loader_version: profile.loader_version.clone(),
                java_version: None,
                side: None,
            },
            &[CompatMetadata {
                kind: Some(kind.clone()),
                game_versions: version.game_versions,
                loaders: version.loaders,
                mod_ids: Some(inspection.declared_mod_ids.clone()),
                ..Default::default()
            }],
        );
        let compatibility = match assessment.state {
            State::Incompatible => return Err(AppError::new(ErrorCode::InstallConflict, OP)),
            State::CompatibleMetadata => "compatible_metadata",
            State::Unknown => "unknown",
            State::PotentialConflict => "potential_conflict",
        };
        let snapshots = self.0.storage.profile_snapshots();
        let resolved = snapshots
            .scan_profile(profile_id.as_uuid(), cancel.clone())
            .await?;
        if !resolved.snapshot.complete || resolved.snapshot.stale {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        let paths = self.0.storage.paths().clone();
        let target = path.clone();
        let verify_world = world.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(world) = verify_world {
                paths.verify_datapack_world(profile_id, &world)?;
            }
            paths.check_game_target_safety_and_collision(profile_id, &target, None)?;
            paths.check_game_target_safety_and_collision(
                profile_id,
                &format!("{target}{DISABLED_SUFFIX}"),
                None,
            )
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))??;

        let hashes = LockfileHashes {
            sha256: Some(inspection.sha256.clone()),
            sha1: Some(inspection.sha1.clone()),
            sha512: Some(inspection.sha512.clone()),
        };
        let entry = LockfileEntry {
            entry_id: format!("manual:{}", Uuid::new_v4()),
            content_kind: kind.clone(),
            relative_path: path.clone(),
            filename,
            enabled: true,
            origin: InstalledOrigin::Manual,
            pin: PinMode::None,
            explicit: true,
            project: None,
            version: None,
            file: None,
            version_number: version.version_number,
            size_bytes: Some(inspection.size_bytes),
            hashes: hashes.clone(),
            provenance: LockfileProvenance::default(),
            installed_at: Some(now_utc_iso()),
        };
        let artifact = AcquiredArtifact {
            download_id: None,
            sha256: inspection.sha256.clone(),
            sha1: inspection.sha1.clone(),
            sha512: inspection.sha512.clone(),
            size_bytes: inspection.size_bytes,
            integrity_level: IntegrityLevel::LocalFingerprintOnly,
        };
        let prepared = PreparedTransaction {
            tx_id: InstallTransactionId::generate(),
            source_revision: profile.revision,
            target_revision: Uuid::new_v4(),
            source_state: profile.state,
            profile,
            ops: vec![PlannedOpSpec {
                pin: PinMode::None,
                op_index: 0,
                action_kind: InstallOpAction::Install,
                is_disable_toggle: false,
                content_kind: kind.clone(),
                target: None,
                target_file: None,
                target_version_number: entry.version_number.clone(),
                target_provenance: Some(entry.provenance.clone()),
                installed_entry: None,
                explicit: true,
                source_rel_path: None,
                target_rel_path: Some(path.clone()),
                expected_hashes: ExpectedHashes {
                    sha256: hashes.sha256,
                    sha1: hashes.sha1,
                    sha512: hashes.sha512,
                },
            }],
            counts: InstallOpCounts {
                install: 1,
                ..Default::default()
            },
            total_download_bytes: Some(0),
            backup_bytes: 0,
            staging_bytes: artifact.size_bytes,
            lockfile_had_previous: false,
            lockfile_backup_rel_path: None,
            lockfile_backup_sha256: None,
            local_entry: Some(entry),
            migration: None,
            migration_backup_id: None,
        };
        let transaction = self
            .apply_local_transaction(
                prepared,
                artifact,
                Cursor::new(bytes),
                resolved,
                world,
                &cancel,
            )
            .await?;
        Ok(ImportLocalResult {
            transaction,
            content_kind: kind.clone(),
            relative_path: path,
            title: project.title,
            compatibility,
        })
    }

    async fn apply_local_transaction(
        &self,
        mut prepared: PreparedTransaction,
        artifact: AcquiredArtifact,
        source: impl Read + Seek + Send + 'static,
        resolved: ResolvedProfileSnapshot,
        world: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "apply_local_transaction";
        let profile_id = prepared.profile.id;
        let snapshots = self.0.storage.profile_snapshots();
        // Validate the complete lockfile before any mutation or journal creation.
        let acquired = BTreeMap::from([(0, artifact)]);
        self.build_updated_lockfile_bytes(&prepared, &acquired)
            .await?;
        self.ensure_disk_space(
            DiskBudgetInput {
                download_bytes_needed: 0,
                staging_bytes: prepared.staging_bytes,
                backup_bytes: prepared.backup_bytes,
                lockfile_bytes: self.0.config.lockfile_reserve_bytes,
                safety_margin_bytes: self.0.config.min_free_disk_margin,
            }
            .total_required_bytes(),
        )?;
        let tx_id = prepared.tx_id;
        {
            let mut runtime = self.0.runtime.lock().unwrap();
            if cancel.is_cancelled() {
                return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
            }
            runtime.active_txs.insert(tx_id, cancel.clone());
        }
        let _active = ActiveTxGuard {
            inner: Arc::clone(&self.0),
            tx_id,
        };
        self.ensure_coordinator_started().await?;
        self.create_journal(
            &prepared,
            Uuid::new_v4(),
            resolved.snapshot.state_fingerprint,
            world,
        )
        .await?;
        let staged = self
            .stage_local_content(&prepared, &acquired[&0], source, cancel)
            .await;
        let checked = match staged {
            Ok(()) => snapshots
                .verify_consistency(&resolved.anchor, cancel)
                .await
                .and_then(|consistent| {
                    if consistent {
                        Ok(())
                    } else {
                        Err(AppError::new(ErrorCode::PlanStale, OP))
                    }
                }),
            Err(error) => Err(error),
        };
        if let Err(error) = checked {
            let store = self.0.storage.install();
            let final_state = if cancel.is_cancelled() {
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
                    final_state,
                    Some((error_code_of(&error), None)),
                )
                .await;
            let paths = self.0.storage.paths().clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                paths.cleanup_install_tx_dirs(profile_id, tx_id)
            })
            .await;
            return Err(error);
        }
        let mut integrity = IntegritySummary::default();
        integrity.record(IntegrityLevel::LocalFingerprintOnly);
        let job_id = self.current_job_id();
        if let Err((error, reason)) = self
            .backup_and_apply(&mut prepared, integrity, job_id, cancel)
            .await
        {
            return Err(self
                .handle_post_backup_failure(
                    &prepared,
                    error,
                    reason,
                    cancel.is_cancelled(),
                    integrity,
                )
                .await);
        }
        self.commit_transaction(&prepared, &acquired, integrity, job_id, cancel)
            .await
    }

    async fn stage_local_content(
        &self,
        prepared: &PreparedTransaction,
        artifact: &AcquiredArtifact,
        mut source: impl Read + Seek + Send + 'static,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let store = self.0.storage.install();
        let tx_id = prepared.tx_id;
        store
            .transition_transaction_state(tx_id, InstallTransactionState::Verifying)
            .await?;
        let paths = self.0.storage.paths().clone();
        let pid = prepared.profile.id;
        let sha = artifact.sha256.clone();
        let size = artifact.size_bytes;
        let limits = self.0.config.archive_limits;
        let stage_cancel = cancel.clone();
        let staged = tauri::async_runtime::spawn_blocking(move || {
            paths.stage_verified_artifact_file(
                pid,
                tx_id,
                0,
                &mut source,
                Some(size),
                &sha,
                &limits,
                &stage_cancel,
            )
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "stage_local_content"))??;
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "stage_local_content",
            ));
        }
        store
            .record_op_artifact_ready(
                tx_id,
                0,
                OpArtifactReady {
                    download_id: None,
                    actual_size: staged.size_bytes,
                    actual_sha256: &staged.sha256,
                    actual_sha1: &staged.sha1,
                    actual_sha512: &staged.sha512,
                    integrity_level: artifact.integrity_level,
                },
            )
            .await?;
        store.record_op_staged(tx_id, 0, &staged.rel_path).await?;
        #[cfg(test)]
        self.0.fault_injector.check(FaultPoint::AfterStage(0))?;
        Ok(())
    }
}
