//! Bounded, read-only installation preview service and typed IPC DTOs.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use modhub::{
    dependencies::{
        DependencyObservation, EvidenceStatus, RelationContext, RelationKind, RelationOrigin,
        RelationTarget,
        compatibility::{
            Assessment, Code as CompatCode, Field as CompatField, Inputs,
            Metadata as CompatMetadata, Side, State as CompatState, Subject,
        },
        evaluation::AssessedRelationship,
        graph::{EdgeRole, Issue, Limit, Problem, Selection},
        resolver::{
            ResolveLimits, ResolveRequest, Resolver,
            preview::{
                ActionCause, ActionConfirmation, ActionFingerprint, Alternative, AlternativeChange,
                ChannelPolicy, ConfirmationReason, ConfirmationRejection, ConfirmationRequirement,
                ConfirmationToken, ConflictReason, CoverageGap, CoverageGapReason, DependentImpact,
                DependentKind, FreshnessCheck, FreshnessSnapshot, InstallPlan, InstallationPolicy,
                InstalledArtifactRef, InstalledOrigin, InstalledSnapshot, ManualDownload,
                ManualReason, OrphanSuggestion, PinMode, PlanStatus, ProposedAction,
                ReconciledAction, ReconciledActionKind, ReconciliationRequest,
                RejectedConfirmation, RelationshipChoice, RemovalRequest, RemoveReason,
                ReplaceReason, ReverseDependencyCoverage, ReverseDependencyImpact,
                SnapshotFingerprint, SnapshotIntegrity, StaleReason, VersionOrder,
                VersionOrderUncertainty, build_context_state_digest,
                compute_freshness_snapshot_with_state_digest,
            },
        },
    },
    error::{AppError, ErrorCode},
    jobs::{JobId, JobManager, JobOutcome, JobProgress},
    lockfile::{ProfileInstalledSnapshot, SnapshotWarning},
    matching::{Artifact, catalog::Membership},
    profiles::{ProfileId, ProfileLoader},
    providers::{
        ContentKind, ContentProvider, ExternalKey, FileId, GameVersion, Loader, ProjectId,
        Provenance, ReleaseChannel, Source, SourceId, VersionId,
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::storage::Storage;

mod execution;
mod preflight;
pub(crate) use preflight::Preflight;
type WorkspaceOptions = (Vec<PinModeDto>, Option<Preflight>);
pub(crate) use execution::ApplyArgs;

const MAX_ROOTS: usize = 64;
const MAX_REMOVALS: usize = 64;
const MAX_CONFIRMATIONS: usize = 64;
const MAX_RELATIONSHIP_CHOICES: usize = 64;
const MAX_SHORT_TEXT: usize = 128;
const MAX_CONSTRAINT_TEXT: usize = 512;
const MAX_KEY_TEXT: usize = 512;

struct ActivePreview {
    run_id: u64,
    revision: Uuid,
    job_id: Option<JobId>,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct PreviewService {
    execution: Mutex<execution::Execution>,
    next_run_id: AtomicU64,
    active: Mutex<Option<ActivePreview>>,
    closed: CancellationToken,
}

impl PreviewService {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn child_cancellation_token(&self) -> CancellationToken {
        self.closed.child_token()
    }

    pub(crate) fn cancel(&self, revision: Uuid, jobs: &JobManager) {
        let job_to_cancel = {
            let mut active = self.active.lock().unwrap();
            self.execution.lock().unwrap().invalidate(revision);
            if active
                .as_ref()
                .is_some_and(|item| item.revision == revision)
            {
                let old = active.take().unwrap();
                old.cancel.cancel();
                old.job_id
            } else {
                None
            }
        };
        if let Some(job_id) = job_to_cancel {
            let _ = jobs.cancel(job_id);
        }
    }

    pub(crate) fn shutdown(&self, jobs: &JobManager) {
        self.closed.cancel();
        let job_to_cancel = {
            let mut active = self.active.lock().unwrap();
            active.take().map(|old| {
                old.cancel.cancel();
                old.job_id
            })
        };
        if let Some(Some(job_id)) = job_to_cancel {
            let _ = jobs.cancel(job_id);
        }
    }

    pub(crate) async fn run_preview(
        &self,
        request: PreviewRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: Option<Storage>,
        jobs: &JobManager,
    ) -> Result<InstallPlanDto, AppError> {
        self.run_workspace(request, providers, memberships, storage, jobs, None)
            .await
    }

    pub(crate) async fn run_workspace(
        &self,
        request: PreviewRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: Option<Storage>,
        jobs: &JobManager,
        pins: Option<WorkspaceOptions>,
    ) -> Result<InstallPlanDto, AppError> {
        if self.closed.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "preview_installation",
            ));
        }
        let validated = ValidatedPreviewRequest::validate(request, "preview_installation")?;
        if validated.profile_id.is_some() && storage.is_none() {
            return Err(AppError::new(
                ErrorCode::StorageUnavailable,
                "preview_installation",
            ));
        }
        let revision = validated.revision;
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = self.closed.child_token();

        let previous_job = {
            let mut active = self.active.lock().unwrap();
            self.execution.lock().unwrap().clear();
            let prev = active.replace(ActivePreview {
                run_id,
                revision,
                job_id: None,
                cancel: cancel.clone(),
            });
            prev.and_then(|old| {
                old.cancel.cancel();
                old.job_id
            })
        };
        if let Some(job_id) = previous_job {
            let _ = jobs.cancel(job_id);
        }

        let (tx, rx) = oneshot::channel::<Result<execution::PreviewResult, AppError>>();
        let op_cancel = cancel.clone();
        let start_result = jobs.start(move |ctx| async move {
            ctx.report_progress(JobProgress::Indeterminate);
            let job_cancel = ctx.child_cancellation_token();
            let combined = CancellationToken::new();
            let c1 = combined.clone();
            let watch_op = op_cancel.clone();
            let w1 = tauri::async_runtime::spawn(async move {
                watch_op.cancelled().await;
                c1.cancel();
            });
            let c2 = combined.clone();
            let watch_job = job_cancel.clone();
            let w2 = tauri::async_runtime::spawn(async move {
                watch_job.cancelled().await;
                c2.cancel();
            });

            let result = execution::prepare(
                validated,
                pins,
                &providers,
                &memberships,
                storage.as_ref(),
                combined.clone(),
            )
            .await;

            combined.cancel();
            w1.abort();
            w2.abort();

            let cancelled = op_cancel.is_cancelled() || job_cancel.is_cancelled();
            match result {
                Ok(dto) if !cancelled => {
                    let _ = tx.send(Ok(dto));
                    Ok(JobOutcome::Completed)
                }
                Ok(_) => {
                    let _ = tx.send(Err(AppError::new(
                        ErrorCode::ProviderCancelled,
                        "preview_installation",
                    )));
                    Ok(JobOutcome::Cancelled)
                }
                Err(error) if cancelled || is_cancelled_app_error(&error) => {
                    let _ = tx.send(Err(AppError::new(
                        ErrorCode::ProviderCancelled,
                        "preview_installation",
                    )));
                    Ok(JobOutcome::Cancelled)
                }
                Err(app_error) => {
                    let _ = tx.send(Err(app_error.clone()));
                    Err(app_error)
                }
            }
        });

        let job_id = match start_result {
            Ok(id) => {
                let mut active = self.active.lock().unwrap();
                if let Some(current) = active.as_mut()
                    && current.run_id == run_id
                {
                    current.job_id = Some(id);
                }
                id
            }
            Err(error) => {
                self.clear_if_current(run_id);
                return Err(error);
            }
        };

        let mut result = match rx.await {
            Ok(res) => res,
            Err(_) => Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "preview_installation",
            )),
        };

        let is_still_current = {
            let mut active = self.active.lock().unwrap();
            if active.as_ref().is_some_and(|item| item.run_id == run_id) {
                active.take();
                if let Ok((_, pending)) = &mut result
                    && let Some(prepared) = pending.take()
                    && !cancel.is_cancelled()
                {
                    self.execution.lock().unwrap().publish(prepared);
                }
                true
            } else {
                false
            }
        };

        if !is_still_current || cancel.is_cancelled() {
            let _ = jobs.cancel(job_id);
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "preview_installation",
            ));
        }

        result.map(|(dto, _)| dto)
    }

    pub(crate) async fn verify_freshness(
        &self,
        request: VerifyFreshnessRequest,
        memberships: &[Membership],
        storage: Option<&Storage>,
    ) -> Result<FreshnessCheckDto, AppError> {
        let expected = parse_freshness_snapshot(request.expected, "verify_preview_freshness")?;
        let validated =
            ValidatedPreviewRequest::validate(request.request, "verify_preview_freshness")?;

        let (
            game_version,
            loader,
            loader_version,
            installed_snapshot,
            metadata,
            observations,
            state_digest,
            snapshot_integrity,
        ) = resolve_trusted_inputs(
            &validated,
            storage,
            self.child_cancellation_token(),
            "verify_preview_freshness",
        )
        .await?;

        let resolve_request = ResolveRequest {
            revision: validated.revision,
            roots: &validated.roots,
            game_version,
            loader,
            memberships,
            observations: &observations,
        };
        let inputs = Inputs {
            loader_version,
            java_version: validated.java_version.clone(),
            side: validated.side,
            installed: &[],
            metadata,
        };
        let reconciliation = ReconciliationRequest {
            policy: &validated.policy,
            relationship_choices: &validated.relationship_choices,
            snapshot: &installed_snapshot,
            removals: &validated.removals,
            confirmations: &validated.confirmations,
        };
        let current = compute_freshness_snapshot_with_state_digest(
            &resolve_request,
            &inputs,
            &reconciliation,
            state_digest.as_deref(),
        )
        .map_err(AppError::from)?;

        let mut reasons = Vec::new();
        if expected.revision != current.revision {
            reasons.push(StaleReason::RevisionMismatch {
                expected: expected.revision,
                actual: current.revision,
            });
        }
        if expected.profile_revision != current.profile_revision {
            reasons.push(StaleReason::ProfileRevisionMismatch {
                expected: expected.profile_revision,
                actual: current.profile_revision,
            });
        }
        if expected.snapshot_fingerprint != current.snapshot_fingerprint {
            reasons.push(StaleReason::InputsChanged {
                expected: expected.snapshot_fingerprint,
                actual: current.snapshot_fingerprint.clone(),
            });
        }
        if !snapshot_integrity.complete {
            reasons.push(StaleReason::IncompleteSnapshot);
        }
        if snapshot_integrity.stale {
            reasons.push(StaleReason::ConcurrentModification);
        }
        let check = if reasons.is_empty() {
            FreshnessCheck::Fresh
        } else {
            FreshnessCheck::Stale(reasons)
        };
        Ok(FreshnessCheckDto::from_check(&check, &current))
    }

    fn clear_if_current(&self, run_id: u64) {
        let mut active = self.active.lock().unwrap();
        if active.as_ref().is_some_and(|item| item.run_id == run_id) {
            active.take();
        }
    }
}

fn is_cancelled_app_error(error: &AppError) -> bool {
    serde_json::to_value(error)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_owned))
        .is_some_and(|code| code == "PROVIDER_CANCELLED")
}

pub(crate) fn profile_loader_to_provider_loader(loader: ProfileLoader) -> Loader {
    match loader {
        ProfileLoader::Vanilla => Loader::Other("vanilla".to_owned()),
        ProfileLoader::Fabric => Loader::Fabric,
        ProfileLoader::Forge => Loader::Forge,
        ProfileLoader::NeoForge => Loader::NeoForge,
        ProfileLoader::Quilt => Loader::Quilt,
    }
}

#[allow(clippy::type_complexity)]
async fn resolve_trusted_inputs(
    validated: &ValidatedPreviewRequest,
    storage: Option<&Storage>,
    cancel: CancellationToken,
    op: &'static str,
) -> Result<
    (
        GameVersion,
        Loader,
        Option<String>,
        InstalledSnapshot,
        BTreeMap<Subject, Vec<CompatMetadata>>,
        Vec<DependencyObservation>,
        Option<String>,
        SnapshotIntegrity,
    ),
    AppError,
> {
    if let Some(profile_id) = validated.profile_id {
        let storage = storage.ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, op))?;
        let resolved = storage
            .profile_snapshots()
            .scan_profile(profile_id.as_uuid(), cancel)
            .await?;
        let game_version = GameVersion(
            ExternalKey::try_from(resolved.profile.game_version.clone())
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?,
        );
        let loader = profile_loader_to_provider_loader(resolved.profile.loader);
        let loader_version = resolved.profile.loader_version.clone();
        let installed = resolved.snapshot.to_resolver_snapshot();
        // Trusted lockfile/local metadata overrides any frontend `kind` hint for known projects.
        let mut metadata = validated.metadata.clone();
        for project in resolved.project_kinds.keys() {
            metadata.remove(&Subject::Project(project.clone()));
        }
        for (subject, records) in resolved.local_metadata {
            metadata.entry(subject).or_default().extend(records);
        }
        let integrity = SnapshotIntegrity {
            complete: resolved.snapshot.complete,
            stale: resolved.snapshot.stale,
        };
        let digest = build_context_state_digest(
            Some(&resolved.snapshot.state_fingerprint),
            validated.datapack_world.as_deref(),
        );
        Ok((
            game_version,
            loader,
            loader_version,
            installed,
            metadata,
            resolved.local_observations,
            digest,
            integrity,
        ))
    } else {
        let digest = build_context_state_digest(None, validated.datapack_world.as_deref());
        Ok((
            validated.game_version.clone(),
            validated.loader.clone(),
            validated.loader_version.clone(),
            InstalledSnapshot::default(),
            validated.metadata.clone(),
            Vec::new(),
            digest,
            SnapshotIntegrity::default(),
        ))
    }
}

pub(crate) async fn execute_profile_preview_plan(
    request: PreviewRequest,
    providers: &[Arc<dyn ContentProvider>],
    memberships: &[Membership],
    storage: Option<&Storage>,
    cancel: CancellationToken,
) -> Result<
    (
        InstallPlan,
        Option<ProfileInstalledSnapshot>,
        BTreeMap<ProjectId, ContentKind>,
        Option<String>,
    ),
    AppError,
> {
    let validated = ValidatedPreviewRequest::validate(request, "preview_installation")?;
    execute_validated_preview_plan(&validated, providers, memberships, storage, cancel, None).await
}

async fn execute_validated_preview_plan(
    validated: &ValidatedPreviewRequest,
    providers: &[Arc<dyn ContentProvider>],
    memberships: &[Membership],
    storage: Option<&Storage>,
    cancel: CancellationToken,
    workspace: Option<&modhub::drafts::PersistentDraft>,
) -> Result<
    (
        InstallPlan,
        Option<ProfileInstalledSnapshot>,
        BTreeMap<ProjectId, ContentKind>,
        Option<String>,
    ),
    AppError,
> {
    let mut project_kinds = validated.project_kinds.clone();

    let (
        game_version,
        loader,
        loader_version,
        installed_snapshot,
        metadata,
        observations,
        mut profile_snapshot,
        anchor,
    ) = if let Some(profile_id) = validated.profile_id {
        let storage = storage
            .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, "preview_installation"))?;
        let resolved = storage
            .profile_snapshots()
            .scan_profile(profile_id.as_uuid(), cancel.clone())
            .await?;
        let game_version = GameVersion(
            ExternalKey::try_from(resolved.profile.game_version.clone()).map_err(|_| {
                AppError::new(ErrorCode::ProfileStorageFailed, "preview_installation")
            })?,
        );
        let loader = profile_loader_to_provider_loader(resolved.profile.loader);
        let loader_version = resolved.profile.loader_version.clone();
        let installed = resolved.snapshot.to_resolver_snapshot();
        let mut merged_meta = validated.metadata.clone();
        // Trusted lockfile/local kinds always take precedence over untrusted frontend hints.
        for (project, kind) in resolved.project_kinds {
            merged_meta.remove(&Subject::Project(project.clone()));
            project_kinds.insert(project, kind);
        }
        for (subject, records) in resolved.local_metadata {
            merged_meta.entry(subject).or_default().extend(records);
        }
        (
            game_version,
            loader,
            loader_version,
            installed,
            merged_meta,
            resolved.local_observations,
            Some(resolved.snapshot),
            Some(resolved.anchor),
        )
    } else {
        (
            validated.game_version.clone(),
            validated.loader.clone(),
            validated.loader_version.clone(),
            InstalledSnapshot::default(),
            validated.metadata.clone(),
            Vec::new(),
            None,
            None,
        )
    };

    let snapshot_integrity =
        profile_snapshot
            .as_ref()
            .map_or_else(SnapshotIntegrity::default, |s| SnapshotIntegrity {
                complete: s.complete,
                stale: s.stale,
            });
    let state_digest = build_context_state_digest(
        profile_snapshot
            .as_ref()
            .map(|s| s.state_fingerprint.as_str()),
        validated.datapack_world.as_deref(),
    );

    let state_digest = crate::install_engine::bind_workspace(state_digest, workspace)?;
    let provider_refs: Vec<&dyn ContentProvider> = providers.iter().map(|p| p.as_ref()).collect();
    let resolver =
        Resolver::new(provider_refs, ResolveLimits::default()).map_err(AppError::from)?;
    let resolve_request = ResolveRequest {
        revision: validated.revision,
        roots: &validated.roots,
        game_version,
        loader,
        memberships,
        observations: &observations,
    };
    let inputs = Inputs {
        loader_version,
        java_version: validated.java_version.clone(),
        side: validated.side,
        installed: &[],
        metadata,
    };
    let reconciliation = ReconciliationRequest {
        policy: &validated.policy,
        relationship_choices: &validated.relationship_choices,
        snapshot: &installed_snapshot,
        removals: &validated.removals,
        confirmations: &validated.confirmations,
    };
    let mut plan = resolver
        .preview_profile_reconciliation(
            resolve_request,
            &inputs,
            &reconciliation,
            snapshot_integrity,
            state_digest.as_deref(),
            cancel.clone(),
        )
        .await
        .map_err(AppError::from)?;

    // Post-resolution consistency check: detect files/lockfile/profile revision
    // changes that occurred while the Resolver was fetching metadata or planning.
    if let (Some(storage), Some(anchor), Some(snap)) =
        (storage, anchor.as_ref(), profile_snapshot.as_mut())
        && !snap.stale
    {
        let consistent = storage
            .profile_snapshots()
            .verify_consistency(anchor, &cancel)
            .await?;
        if !consistent {
            snap.stale = true;
            snap.complete = false;
            if !snap
                .warnings
                .contains(&SnapshotWarning::ConcurrentChangeDetected)
            {
                snap.warnings
                    .push(SnapshotWarning::ConcurrentChangeDetected);
            }
            plan = plan.with_concurrent_change();
        }
    }

    Ok((
        plan,
        profile_snapshot,
        project_kinds,
        validated.datapack_world.clone(),
    ))
}

async fn execute_validated_preview(
    validated: &ValidatedPreviewRequest,
    providers: &[Arc<dyn ContentProvider>],
    memberships: &[Membership],
    storage: Option<&Storage>,
    cancel: CancellationToken,
) -> Result<InstallPlanDto, AppError> {
    let (plan, profile_snapshot, project_kinds, datapack_world) =
        execute_validated_preview_plan(validated, providers, memberships, storage, cancel, None)
            .await?;
    Ok(project_plan(
        &plan,
        &project_kinds,
        datapack_world.as_deref(),
        profile_snapshot,
    ))
}

// ============================================================================
// Incoming IPC DTOs (strictly validated)
// ============================================================================

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRequest {
    pub revision: Uuid,
    /// Optional target profile UUID. When present, profile environment, lockfile,
    /// and installed files are loaded strictly by the trusted Rust backend.
    /// Untrusted frontend assertions about installed files are forbidden.
    #[serde(default)]
    pub profile_id: Option<Uuid>,
    pub game_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<SideInput>,
    #[serde(default)]
    pub datapack_world: Option<String>,
    #[serde(default)]
    pub roots: Vec<PreviewSelectionInput>,
    #[serde(default)]
    pub policy: PreviewPolicyInput,
    #[serde(default)]
    pub relationship_choices: Vec<RelationshipChoiceDto>,
    #[serde(default)]
    pub removals: Vec<RemovalRequestInput>,
    #[serde(default)]
    pub confirmations: Vec<ConfirmationTokenDto>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyFreshnessRequest {
    pub expected: FreshnessSnapshotDto,
    pub request: PreviewRequest,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SideInput {
    Client,
    Server,
}

impl From<SideInput> for Side {
    fn from(value: SideInput) -> Self {
        match value {
            SideInput::Client => Side::Client,
            SideInput::Server => Side::Server,
        }
    }
}

impl From<Side> for SideInput {
    fn from(value: Side) -> Self {
        match value {
            Side::Client => SideInput::Client,
            Side::Server => SideInput::Server,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewSelectionInput {
    pub project: ProjectId,
    pub version: VersionId,
    #[serde(default)]
    pub file: Option<FileId>,
    #[serde(default)]
    pub kind: Option<ContentKind>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChannelPolicyDto {
    #[default]
    ReleaseOnly,
    IncludeBeta,
    IncludeAlpha,
}

impl From<ChannelPolicyDto> for ChannelPolicy {
    fn from(value: ChannelPolicyDto) -> Self {
        match value {
            ChannelPolicyDto::ReleaseOnly => ChannelPolicy::ReleaseOnly,
            ChannelPolicyDto::IncludeBeta => ChannelPolicy::IncludeBeta,
            ChannelPolicyDto::IncludeAlpha => ChannelPolicy::IncludeAlpha,
        }
    }
}

impl From<ChannelPolicy> for ChannelPolicyDto {
    fn from(value: ChannelPolicy) -> Self {
        match value {
            ChannelPolicy::ReleaseOnly => ChannelPolicyDto::ReleaseOnly,
            ChannelPolicy::IncludeBeta => ChannelPolicyDto::IncludeBeta,
            ChannelPolicy::IncludeAlpha => ChannelPolicyDto::IncludeAlpha,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewPolicyInput {
    #[serde(default)]
    pub channels: ChannelPolicyDto,
    #[serde(default)]
    pub allowed_sources: Option<Vec<Source>>,
    #[serde(default)]
    pub preferred_source: Option<Source>,
    #[serde(default)]
    pub allow_source_alternatives: bool,
    #[serde(default)]
    pub replace_compatible_installed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(
    deny_unknown_fields,
    tag = "scope",
    content = "id",
    rename_all = "snake_case"
)]
pub(crate) enum ArtifactDto {
    Version(VersionId),
    File(FileId),
}

impl From<ArtifactDto> for Artifact {
    fn from(value: ArtifactDto) -> Self {
        match value {
            ArtifactDto::Version(id) => Artifact::Version(id),
            ArtifactDto::File(id) => Artifact::File(id),
        }
    }
}

impl From<&Artifact> for ArtifactDto {
    fn from(value: &Artifact) -> Self {
        match value {
            Artifact::Version(id) => ArtifactDto::Version(id.clone()),
            Artifact::File(id) => ArtifactDto::File(id.clone()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelationOriginDto {
    pub project: ProjectId,
    #[serde(default)]
    pub artifact: Option<ArtifactDto>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelationTargetDto {
    #[serde(default)]
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub artifact: Option<ArtifactDto>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub declared_mod_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelationContextDto {
    #[serde(default)]
    pub game_versions: Option<Vec<String>>,
    #[serde(default)]
    pub loaders: Option<Vec<Loader>>,
    #[serde(default)]
    pub version_constraint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RelationKindDto {
    Required,
    Optional,
    Recommended,
    Incompatible,
    Embedded,
    Addon,
    Dependent,
    Mention,
    Ambiguous,
    NotRequired,
    Unknown(String),
}

impl From<&RelationKind> for RelationKindDto {
    fn from(value: &RelationKind) -> Self {
        match value {
            RelationKind::Required => Self::Required,
            RelationKind::Optional => Self::Optional,
            RelationKind::Recommended => Self::Recommended,
            RelationKind::Incompatible => Self::Incompatible,
            RelationKind::Embedded => Self::Embedded,
            RelationKind::Addon => Self::Addon,
            RelationKind::Dependent => Self::Dependent,
            RelationKind::Mention => Self::Mention,
            RelationKind::Ambiguous => Self::Ambiguous,
            RelationKind::NotRequired => Self::NotRequired,
            RelationKind::Unknown(text) => Self::Unknown(text.clone()),
        }
    }
}

impl From<RelationKindDto> for RelationKind {
    fn from(value: RelationKindDto) -> Self {
        match value {
            RelationKindDto::Required => Self::Required,
            RelationKindDto::Optional => Self::Optional,
            RelationKindDto::Recommended => Self::Recommended,
            RelationKindDto::Incompatible => Self::Incompatible,
            RelationKindDto::Embedded => Self::Embedded,
            RelationKindDto::Addon => Self::Addon,
            RelationKindDto::Dependent => Self::Dependent,
            RelationKindDto::Mention => Self::Mention,
            RelationKindDto::Ambiguous => Self::Ambiguous,
            RelationKindDto::NotRequired => Self::NotRequired,
            RelationKindDto::Unknown(text) => Self::Unknown(text),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelationshipChoiceDto {
    pub origin: RelationOriginDto,
    pub target: RelationTargetDto,
    pub kind: RelationKindDto,
    pub context: RelationContextDto,
}

impl From<&RelationshipChoice> for RelationshipChoiceDto {
    fn from(value: &RelationshipChoice) -> Self {
        Self {
            origin: RelationOriginDto {
                project: value.origin.project.clone(),
                artifact: value.origin.artifact.as_ref().map(ArtifactDto::from),
            },
            target: RelationTargetDto {
                project: value.target.project.clone(),
                artifact: value.target.artifact.as_ref().map(ArtifactDto::from),
                filename: value.target.filename.clone(),
                declared_mod_id: value.target.declared_mod_id.clone(),
            },
            kind: RelationKindDto::from(&value.kind),
            context: RelationContextDto {
                game_versions: value
                    .context
                    .game_versions
                    .as_ref()
                    .map(|list| list.iter().map(|v| v.0.as_str().to_owned()).collect()),
                loaders: value.context.loaders.clone(),
                version_constraint: value.context.version_constraint.clone(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InstalledOriginDto {
    Managed,
    Manual,
    Unknown,
}

impl From<InstalledOriginDto> for InstalledOrigin {
    fn from(value: InstalledOriginDto) -> Self {
        match value {
            InstalledOriginDto::Managed => InstalledOrigin::Managed,
            InstalledOriginDto::Manual => InstalledOrigin::Manual,
            InstalledOriginDto::Unknown => InstalledOrigin::Unknown,
        }
    }
}

impl From<InstalledOrigin> for InstalledOriginDto {
    fn from(value: InstalledOrigin) -> Self {
        match value {
            InstalledOrigin::Managed => InstalledOriginDto::Managed,
            InstalledOrigin::Manual => InstalledOriginDto::Manual,
            InstalledOrigin::Unknown => InstalledOriginDto::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PinModeDto {
    #[default]
    None,
    Version,
    File,
}

impl From<PinModeDto> for PinMode {
    fn from(value: PinModeDto) -> Self {
        match value {
            PinModeDto::None => PinMode::None,
            PinModeDto::Version => PinMode::Version,
            PinModeDto::File => PinMode::File,
        }
    }
}

impl From<PinMode> for PinModeDto {
    fn from(value: PinMode) -> Self {
        match value {
            PinMode::None => PinModeDto::None,
            PinMode::Version => PinModeDto::Version,
            PinMode::File => PinModeDto::File,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub(crate) enum RemovalRequestInput {
    ByKey { key: String },
    ByFile { file: FileId },
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmationTokenDto {
    pub revision: Uuid,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: String,
    pub action_fingerprint: String,
}

impl From<&ConfirmationToken> for ConfirmationTokenDto {
    fn from(value: &ConfirmationToken) -> Self {
        Self {
            revision: value.revision,
            profile_revision: value.profile_revision,
            snapshot_fingerprint: value.snapshot_fingerprint.0.clone(),
            action_fingerprint: value.action_fingerprint.0.clone(),
        }
    }
}

// ============================================================================
// Validated internal representation
// ============================================================================

struct ValidatedPreviewRequest {
    revision: Uuid,
    profile_id: Option<ProfileId>,
    game_version: GameVersion,
    loader: Loader,
    loader_version: Option<String>,
    java_version: Option<String>,
    side: Option<Side>,
    datapack_world: Option<String>,
    roots: Vec<Selection>,
    policy: InstallationPolicy,
    relationship_choices: BTreeSet<RelationshipChoice>,
    removals: Vec<RemovalRequest>,
    confirmations: Vec<ActionConfirmation>,
    metadata: BTreeMap<Subject, Vec<CompatMetadata>>,
    project_kinds: BTreeMap<ProjectId, ContentKind>,
}

impl ValidatedPreviewRequest {
    fn validate(input: PreviewRequest, command: &'static str) -> Result<Self, AppError> {
        let invalid = || AppError::invalid_request(command);
        if input.revision.get_version() != Some(uuid::Version::Random) {
            return Err(invalid());
        }
        let profile_id = input
            .profile_id
            .map(ProfileId::from_uuid)
            .transpose()
            .map_err(|_| invalid())?;
        if !safe_text(&input.game_version, 1, 64) {
            return Err(invalid());
        }
        let game_version =
            GameVersion(ExternalKey::try_from(input.game_version).map_err(|_| invalid())?);
        if !valid_loader(&input.loader) {
            return Err(invalid());
        }
        if let Some(ref v) = input.loader_version
            && !safe_text(v, 1, MAX_SHORT_TEXT)
        {
            return Err(invalid());
        }
        if let Some(ref v) = input.java_version
            && !safe_text(v, 1, MAX_SHORT_TEXT)
        {
            return Err(invalid());
        }
        if let Some(ref world) = input.datapack_world
            && !valid_world_name(world)
        {
            return Err(invalid());
        }
        if input.roots.len() > MAX_ROOTS
            || input.relationship_choices.len() > MAX_RELATIONSHIP_CHOICES
            || input.removals.len() > MAX_REMOVALS
            || input.confirmations.len() > MAX_CONFIRMATIONS
        {
            return Err(invalid());
        }

        let mut roots = Vec::with_capacity(input.roots.len());
        let mut metadata: BTreeMap<Subject, Vec<CompatMetadata>> = BTreeMap::new();
        let mut project_kinds: BTreeMap<ProjectId, ContentKind> = BTreeMap::new();

        for item in input.roots {
            if !valid_source_id(&item.project.0)
                || !valid_source_id(&item.version.0)
                || item.project.0.source() != item.version.0.source()
            {
                return Err(invalid());
            }
            if let Some(ref file) = item.file
                && (file.version != item.version || !valid_external_key(&file.external_file))
            {
                return Err(invalid());
            }
            if let Some(kind) = item.kind {
                if !valid_content_kind(&kind) {
                    return Err(invalid());
                }
                project_kinds.insert(item.project.clone(), kind.clone());
                metadata
                    .entry(Subject::Project(item.project.clone()))
                    .or_default()
                    .push(CompatMetadata {
                        kind: Some(kind),
                        ..Default::default()
                    });
            }
            roots.push(Selection {
                project: item.project,
                version: item.version,
                file: item.file,
            });
        }

        let policy = parse_installation_policy(input.policy, command)?;

        let mut relationship_choices = BTreeSet::new();
        for choice in input.relationship_choices {
            let parsed = validate_relationship_choice(choice, command)?;
            relationship_choices.insert(parsed);
        }

        if roots.is_empty() && profile_id.is_none() {
            return Err(invalid());
        }

        let mut removals = Vec::with_capacity(input.removals.len());
        for removal in input.removals {
            match removal {
                RemovalRequestInput::ByKey { key } => {
                    if !safe_text(&key, 1, MAX_KEY_TEXT) {
                        return Err(invalid());
                    }
                    removals.push(RemovalRequest::ByKey(key));
                }
                RemovalRequestInput::ByFile { file } => {
                    if !valid_source_id(&file.version.0) || !valid_external_key(&file.external_file)
                    {
                        return Err(invalid());
                    }
                    removals.push(RemovalRequest::ByFile(file));
                }
            }
        }

        let confirmations = parse_confirmations(input.confirmations, command)?;

        Ok(Self {
            revision: input.revision,
            profile_id,
            game_version,
            loader: input.loader,
            loader_version: input.loader_version,
            java_version: input.java_version,
            side: input.side.map(Side::from),
            datapack_world: input.datapack_world,
            roots,
            policy,
            relationship_choices,
            removals,
            confirmations,
            metadata,
            project_kinds,
        })
    }
}

pub(crate) fn validate_relationship_choice(
    choice: RelationshipChoiceDto,
    command: &'static str,
) -> Result<RelationshipChoice, AppError> {
    let invalid = || AppError::invalid_request(command);
    if !valid_source_id(&choice.origin.project.0) {
        return Err(invalid());
    }
    if let Some(ref art) = choice.origin.artifact
        && !valid_artifact(art)
    {
        return Err(invalid());
    }
    if let Some(ref proj) = choice.target.project
        && !valid_source_id(&proj.0)
    {
        return Err(invalid());
    }
    if let Some(ref art) = choice.target.artifact
        && !valid_artifact(art)
    {
        return Err(invalid());
    }
    if let Some(ref name) = choice.target.filename
        && !safe_text(name, 1, MAX_KEY_TEXT)
    {
        return Err(invalid());
    }
    if let Some(ref mod_id) = choice.target.declared_mod_id
        && !safe_text(mod_id, 1, MAX_SHORT_TEXT)
    {
        return Err(invalid());
    }
    if let Some(ref constraint) = choice.context.version_constraint
        && !safe_text(constraint, 1, MAX_CONSTRAINT_TEXT)
    {
        return Err(invalid());
    }
    if let RelationKindDto::Unknown(ref text) = choice.kind
        && !safe_text(text, 1, MAX_SHORT_TEXT)
    {
        return Err(invalid());
    }
    let game_versions = match choice.context.game_versions {
        None => None,
        Some(list) => {
            if list.len() > 64 {
                return Err(invalid());
            }
            let mut out = Vec::with_capacity(list.len());
            for item in list {
                if !safe_text(&item, 1, 64) {
                    return Err(invalid());
                }
                out.push(GameVersion(
                    ExternalKey::try_from(item).map_err(|_| invalid())?,
                ));
            }
            Some(out)
        }
    };
    if let Some(ref loaders) = choice.context.loaders
        && (loaders.len() > 16 || loaders.iter().any(|l| !valid_loader(l)))
    {
        return Err(invalid());
    }

    Ok(RelationshipChoice {
        origin: RelationOrigin {
            project: choice.origin.project,
            artifact: choice.origin.artifact.map(Artifact::from),
        },
        target: RelationTarget {
            project: choice.target.project,
            artifact: choice.target.artifact.map(Artifact::from),
            filename: choice.target.filename,
            declared_mod_id: choice.target.declared_mod_id,
        },
        kind: choice.kind.into(),
        context: RelationContext {
            game_versions,
            loaders: choice.context.loaders,
            version_constraint: choice.context.version_constraint,
            ..Default::default()
        },
    })
}

pub(crate) fn parse_freshness_snapshot(
    dto: FreshnessSnapshotDto,
    command: &'static str,
) -> Result<FreshnessSnapshot, AppError> {
    if dto.revision.get_version() != Some(uuid::Version::Random)
        || dto.profile_revision.get_version() != Some(uuid::Version::Random)
        || !valid_hex(&dto.snapshot_fingerprint, 64, 64)
    {
        return Err(AppError::invalid_request(command));
    }
    Ok(FreshnessSnapshot {
        revision: dto.revision,
        profile_revision: dto.profile_revision,
        snapshot_fingerprint: SnapshotFingerprint(dto.snapshot_fingerprint),
    })
}

pub(crate) fn parse_installation_policy(
    policy: PreviewPolicyInput,
    command: &'static str,
) -> Result<InstallationPolicy, AppError> {
    let invalid = || AppError::invalid_request(command);
    let allowed_sources = match policy.allowed_sources {
        None => None,
        Some(list) => {
            if list.len() > 3 {
                return Err(invalid());
            }
            let set: BTreeSet<Source> = list.iter().copied().collect();
            if set.len() != list.len() {
                return Err(invalid());
            }
            Some(set)
        }
    };
    Ok(InstallationPolicy {
        channels: policy.channels.into(),
        allowed_sources,
        preferred_source: policy.preferred_source,
        allow_source_alternatives: policy.allow_source_alternatives,
        replace_compatible_installed: policy.replace_compatible_installed,
    })
}

pub(crate) fn parse_confirmations(
    input: Vec<ConfirmationTokenDto>,
    command: &'static str,
) -> Result<Vec<ActionConfirmation>, AppError> {
    let invalid = || AppError::invalid_request(command);
    if input.len() > MAX_CONFIRMATIONS {
        return Err(invalid());
    }
    let mut confirmations = Vec::with_capacity(input.len());
    for token in input {
        if token.revision.get_version() != Some(uuid::Version::Random)
            || token.profile_revision.get_version() != Some(uuid::Version::Random)
            || !valid_hex(&token.snapshot_fingerprint, 64, 64)
            || !valid_hex(&token.action_fingerprint, 64, 64)
        {
            return Err(invalid());
        }
        confirmations.push(ActionConfirmation {
            token: ConfirmationToken {
                revision: token.revision,
                profile_revision: token.profile_revision,
                snapshot_fingerprint: SnapshotFingerprint(token.snapshot_fingerprint),
                action_fingerprint: ActionFingerprint(token.action_fingerprint),
            },
        });
    }
    Ok(confirmations)
}

pub(crate) fn safe_text(value: &str, min: usize, max: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && value.len() >= min
        && value.len() <= max
        && !value.chars().any(char::is_control)
}

pub(crate) fn valid_world_name(value: &str) -> bool {
    if !safe_text(value, 1, MAX_SHORT_TEXT) {
        return false;
    }
    if value.trim() != value || value == "." || value == ".." || value.ends_with('.') {
        return false;
    }
    if value
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        || value.contains("..")
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or(value)
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(crate) fn valid_hex(value: &str, min: usize, max: usize) -> bool {
    value.len() >= min && value.len() <= max && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn valid_external_key(key: &ExternalKey) -> bool {
    let s = key.as_str();
    !s.is_empty() && s.len() <= MAX_KEY_TEXT && !s.chars().any(char::is_control)
}

pub(crate) fn valid_source_id(id: &SourceId) -> bool {
    match id {
        SourceId::Modrinth(k) | SourceId::Local(k) => valid_external_key(k),
        SourceId::Curseforge(_) => true,
    }
}

fn valid_artifact(artifact: &ArtifactDto) -> bool {
    match artifact {
        ArtifactDto::Version(v) => valid_source_id(&v.0),
        ArtifactDto::File(f) => {
            valid_source_id(&f.version.0) && valid_external_key(&f.external_file)
        }
    }
}

fn valid_loader(loader: &Loader) -> bool {
    match loader {
        Loader::Other(text) => safe_text(text, 1, 64),
        _ => true,
    }
}

fn valid_content_kind(kind: &ContentKind) -> bool {
    match kind {
        ContentKind::Other(text) => safe_text(text, 1, 64),
        _ => true,
    }
}

// ============================================================================
// Outgoing IPC DTOs (strictly public, read-only)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectionDto {
    pub project: ProjectId,
    pub version: VersionId,
    pub file: Option<FileId>,
}

impl From<&Selection> for SelectionDto {
    fn from(value: &Selection) -> Self {
        Self {
            project: value.project.clone(),
            version: value.version.clone(),
            file: value.file.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanStatusDto {
    FullyResolved,
    PartiallyResolved,
    Blocked,
}

impl From<PlanStatus> for PlanStatusDto {
    fn from(value: PlanStatus) -> Self {
        match value {
            PlanStatus::FullyResolved => Self::FullyResolved,
            PlanStatus::PartiallyResolved => Self::PartiallyResolved,
            PlanStatus::Blocked => Self::Blocked,
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct PreviewEnvironmentDto {
    pub game_version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub java_version: Option<String>,
    pub side: Option<SideInput>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct DownloadEstimateDto {
    pub files: usize,
    pub known_bytes: String,
    pub unknown_sizes: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FreshnessSnapshotDto {
    pub revision: Uuid,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: String,
}

impl From<&FreshnessSnapshot> for FreshnessSnapshotDto {
    fn from(value: &FreshnessSnapshot) -> Self {
        Self {
            revision: value.revision,
            profile_revision: value.profile_revision,
            snapshot_fingerprint: value.snapshot_fingerprint.0.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct FreshnessCheckDto {
    pub fresh: bool,
    pub current: FreshnessSnapshotDto,
    pub reasons: Vec<String>,
}

impl FreshnessCheckDto {
    fn from_check(check: &FreshnessCheck, current: &FreshnessSnapshot) -> Self {
        match check {
            FreshnessCheck::Fresh => Self {
                fresh: true,
                current: FreshnessSnapshotDto::from(current),
                reasons: Vec::new(),
            },
            FreshnessCheck::Stale(reasons) => Self {
                fresh: false,
                current: FreshnessSnapshotDto::from(current),
                reasons: reasons.iter().map(stale_reason_code).collect(),
            },
        }
    }
}

fn stale_reason_code(reason: &StaleReason) -> String {
    match reason {
        StaleReason::RevisionMismatch { .. } => "revision_mismatch",
        StaleReason::ProfileRevisionMismatch { .. } => "profile_revision_mismatch",
        StaleReason::InputsChanged { .. } => "inputs_changed",
        StaleReason::MissingConfirmations { .. } => "missing_confirmations",
        StaleReason::RejectedConfirmations { .. } => "rejected_confirmations",
        StaleReason::PlanBlocked => "plan_blocked",
        StaleReason::IncompleteSnapshot => "incomplete_snapshot",
        StaleReason::ConcurrentModification => "concurrent_modification",
        StaleReason::IncompleteGraph => "incomplete_graph",
        StaleReason::UnavailableArtifacts { .. } => "unavailable_artifacts",
    }
    .to_owned()
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct PublicProvenanceDto {
    pub api_version: Option<String>,
    pub fetched_at_unix_ms: Option<u64>,
    pub official_url: Option<String>,
}

impl From<&Provenance> for PublicProvenanceDto {
    fn from(value: &Provenance) -> Self {
        Self {
            api_version: value.api_version.clone(),
            fetched_at_unix_ms: value.fetched_at_unix_ms,
            official_url: value.official_url.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct TargetLocationDto {
    pub bucket: String,
    pub path_label: String,
    pub requires_world: bool,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct InstalledArtifactDto {
    pub key: String,
    pub selection: Option<SelectionDto>,
    pub version_number: Option<String>,
    pub filename: String,
    pub in_lockfile: bool,
    pub origin: InstalledOriginDto,
    pub pin: PinModeDto,
    pub locally_modified: bool,
    pub provenance: PublicProvenanceDto,
}

impl From<&InstalledArtifactRef> for InstalledArtifactDto {
    fn from(value: &InstalledArtifactRef) -> Self {
        Self {
            key: value.key.clone(),
            selection: value.selection.as_ref().map(SelectionDto::from),
            version_number: value.version_number.clone(),
            filename: value.filename.clone(),
            in_lockfile: value.in_lockfile,
            origin: value.origin.into(),
            pin: value.pin.into(),
            locally_modified: value.locally_modified,
            provenance: PublicProvenanceDto::from(&value.provenance),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct ManualDownloadDto {
    pub file: FileId,
    pub official_url: String,
    pub reason: String,
}

impl From<&ManualDownload> for ManualDownloadDto {
    fn from(value: &ManualDownload) -> Self {
        Self {
            file: value.file.clone(),
            official_url: value.official_url.clone(),
            reason: manual_reason_code(value.reason).to_owned(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct ConfirmationRequirementDto {
    pub token: ConfirmationTokenDto,
    pub reasons: Vec<String>,
}

impl From<&ConfirmationRequirement> for ConfirmationRequirementDto {
    fn from(value: &ConfirmationRequirement) -> Self {
        Self {
            token: ConfirmationTokenDto::from(&value.token),
            reasons: value
                .reasons
                .iter()
                .map(|r| confirmation_reason_code(*r).to_owned())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct DependentImpactDto {
    pub installed_key: String,
    pub selection: SelectionDto,
    pub kind: String,
    pub constraint: Option<String>,
}

impl From<&DependentImpact> for DependentImpactDto {
    fn from(value: &DependentImpact) -> Self {
        Self {
            installed_key: value.installed_key.clone(),
            selection: SelectionDto::from(&value.selection),
            kind: dependent_kind_code(value.kind).to_owned(),
            constraint: value.constraint.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct CoverageGapDto {
    pub installed_key: String,
    pub reason: String,
}

impl From<&CoverageGap> for CoverageGapDto {
    fn from(value: &CoverageGap) -> Self {
        Self {
            installed_key: value.installed_key.clone(),
            reason: coverage_gap_code(&value.reason).to_owned(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct ReverseDependencyImpactDto {
    pub coverage: String,
    pub dependents: Vec<DependentImpactDto>,
    pub coverage_gaps: Vec<CoverageGapDto>,
}

impl From<&ReverseDependencyImpact> for ReverseDependencyImpactDto {
    fn from(value: &ReverseDependencyImpact) -> Self {
        Self {
            coverage: reverse_coverage_code(value.coverage).to_owned(),
            dependents: value
                .dependents
                .iter()
                .map(DependentImpactDto::from)
                .collect(),
            coverage_gaps: value
                .coverage_gaps
                .iter()
                .map(CoverageGapDto::from)
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct ReconciledActionDto {
    pub kind: String,
    pub proposed_kind: Option<String>,
    pub version_order: Option<String>,
    pub replace_reason: Option<String>,
    pub remove_reason: Option<String>,
    pub conflict_reasons: Vec<String>,
    pub target_location: TargetLocationDto,
    pub installed: Option<InstalledArtifactDto>,
    pub target: Option<SelectionDto>,
    pub target_filename: Option<String>,
    pub target_size_bytes: Option<u64>,
    pub target_version_number: Option<String>,
    pub target_provenance: Option<PublicProvenanceDto>,
    pub selected_by_user: bool,
    pub causes: Vec<String>,
    pub confirmation: Option<ConfirmationRequirementDto>,
    pub confirmed: bool,
    pub reverse_impact: Option<ReverseDependencyImpactDto>,
    pub manual_download: Option<ManualDownloadDto>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PreviewRelationshipDto {
    pub from_project: ProjectId,
    pub from_version: VersionId,
    pub to_project: Option<ProjectId>,
    pub to_version: Option<VersionId>,
    pub role: String,
    pub selected_by_user: bool,
    pub selectable: bool,
    pub choice: Option<RelationshipChoiceDto>,
    pub relationship: AssessedRelationship,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct CompatibilityFindingDto {
    pub state: String,
    pub subject: String,
    pub reasons: Vec<CompatibilityReasonDto>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct CompatibilityReasonDto {
    pub field: String,
    pub code: String,
    pub expected: Vec<String>,
    pub actual: Option<String>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct PreviewIssueDto {
    pub code: String,
    pub root: Option<SelectionDto>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum AlternativeChangeDto {
    ReplaceRoot {
        from: SelectionDto,
        to: SelectionDto,
    },
    SelectDependency {
        from: Option<SelectionDto>,
        to: SelectionDto,
    },
    OmitRelationship {
        choice: RelationshipChoiceDto,
    },
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct AlternativeDto {
    pub change: AlternativeChangeDto,
    pub resolves_count: usize,
    pub files: Vec<SelectionDto>,
    pub manual_downloads: Vec<ManualDownloadDto>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct AlternativeSearchDto {
    pub checked: usize,
    pub incomplete: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct OrphanSuggestionDto {
    pub installed: InstalledArtifactDto,
    pub reverse_impact: ReverseDependencyImpactDto,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct RejectedConfirmationDto {
    pub token: ConfirmationTokenDto,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InstallPlanDto {
    pub plan_id: Option<Uuid>,
    pub revision: Uuid,
    pub status: PlanStatusDto,
    pub environment: PreviewEnvironmentDto,
    pub datapack_world: Option<String>,
    pub datapack_world_required: bool,
    pub selections: Vec<SelectionDto>,
    pub policy: PreviewPolicyInput,
    pub download_estimate: DownloadEstimateDto,
    pub freshness: FreshnessSnapshotDto,
    pub reverse_coverage: String,
    pub compatibility_state: String,
    pub compatibility_findings: Vec<CompatibilityFindingDto>,
    pub actions: Vec<ReconciledActionDto>,
    pub relationships: Vec<PreviewRelationshipDto>,
    pub issues: Vec<PreviewIssueDto>,
    pub alternatives: Vec<AlternativeDto>,
    pub alternative_search: AlternativeSearchDto,
    pub orphan_suggestions: Vec<OrphanSuggestionDto>,
    pub rejected_confirmations: Vec<RejectedConfirmationDto>,
    pub profile_snapshot: Option<ProfileInstalledSnapshot>,
}

pub(crate) fn project_plan(
    plan: &InstallPlan,
    project_kinds: &BTreeMap<ProjectId, ContentKind>,
    datapack_world: Option<&str>,
    profile_snapshot: Option<ProfileInstalledSnapshot>,
) -> InstallPlanDto {
    let mut datapack_world_required = false;
    let actions: Vec<ReconciledActionDto> = plan
        .actions()
        .iter()
        .map(|action| {
            let project_id = action.target.as_ref().map(|s| &s.project).or_else(|| {
                action
                    .installed
                    .as_ref()
                    .and_then(|i| i.selection.as_ref().map(|s| &s.project))
            });
            let kind = project_id.and_then(|id| project_kinds.get(id));
            let location = target_location(kind, datapack_world);
            if location.requires_world {
                datapack_world_required = true;
            }
            project_action(action, location)
        })
        .collect();

    let graph = plan.graph();
    let relationships = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let from = graph.nodes.get(edge.from)?;
            let to = edge.to.and_then(|idx| graph.nodes.get(idx));
            let can_select = is_selectable_edge(edge.role, &edge.relationship);
            let choice = can_select.then(|| {
                RelationshipChoiceDto::from(&RelationshipChoice::from(&edge.relationship))
            });
            Some(PreviewRelationshipDto {
                from_project: from.project.clone(),
                from_version: from.version.clone(),
                to_project: to.map(|n| n.project.clone()),
                to_version: to.map(|n| n.version.clone()),
                role: edge_role_code(edge.role).to_owned(),
                selected_by_user: edge.selected_by_user,
                selectable: can_select,
                choice,
                relationship: edge.relationship.clone(),
            })
        })
        .collect();

    let compatibility_findings = plan
        .compatibility()
        .nodes
        .values()
        .flatten()
        .filter(|assessment| !assessment.reasons.is_empty())
        .map(|assessment| CompatibilityFindingDto {
            state: compat_state_code(assessment.state).to_owned(),
            subject: format_subject(&assessment.subject),
            reasons: assessment
                .reasons
                .iter()
                .map(|r| CompatibilityReasonDto {
                    field: compat_field_code(r.field).to_owned(),
                    code: compat_code_name(r.code).to_owned(),
                    expected: r.expected.clone(),
                    actual: r.actual.clone(),
                })
                .collect(),
        })
        .collect();

    let issues = graph.issues.iter().map(project_issue).collect();
    let alternatives = plan
        .alternatives()
        .iter()
        .map(project_alternative)
        .collect();
    let alternative_search = AlternativeSearchDto {
        checked: plan.alternative_search().checked,
        incomplete: plan
            .alternative_search()
            .incomplete
            .iter()
            .map(|p| problem_code(p).to_owned())
            .collect(),
    };
    let orphan_suggestions = plan
        .orphan_suggestions()
        .iter()
        .map(|item: &OrphanSuggestion| OrphanSuggestionDto {
            installed: InstalledArtifactDto::from(&item.installed),
            reverse_impact: ReverseDependencyImpactDto::from(&item.reverse_impact),
        })
        .collect();
    let rejected_confirmations = plan
        .rejected_confirmations()
        .iter()
        .map(|item: &RejectedConfirmation| RejectedConfirmationDto {
            token: ConfirmationTokenDto::from(&item.token),
            reason: confirmation_rejection_code(item.reason).to_owned(),
        })
        .collect();

    let env = plan.environment();
    let policy = plan.policy();
    let estimate = plan.download_estimate();

    InstallPlanDto {
        plan_id: None,
        revision: plan.revision(),
        status: plan.status().into(),
        environment: PreviewEnvironmentDto {
            game_version: env.game_version.0.as_str().to_owned(),
            loader: env.loader.clone(),
            loader_version: env.loader_version.clone(),
            java_version: env.java_version.clone(),
            side: env.side.map(SideInput::from),
        },
        datapack_world: datapack_world.map(ToOwned::to_owned),
        datapack_world_required,
        selections: plan.selections().iter().map(SelectionDto::from).collect(),
        policy: PreviewPolicyInput {
            channels: policy.channels.into(),
            allowed_sources: policy
                .allowed_sources
                .as_ref()
                .map(|set| set.iter().copied().collect()),
            preferred_source: policy.preferred_source,
            allow_source_alternatives: policy.allow_source_alternatives,
            replace_compatible_installed: policy.replace_compatible_installed,
        },
        download_estimate: DownloadEstimateDto {
            files: estimate.files,
            known_bytes: estimate.known_bytes.to_string(),
            unknown_sizes: estimate.unknown_sizes,
        },
        freshness: FreshnessSnapshotDto::from(plan.freshness()),
        reverse_coverage: reverse_coverage_code(plan.reverse_coverage()).to_owned(),
        compatibility_state: compat_state_code(plan.compatibility().state).to_owned(),
        compatibility_findings,
        actions,
        relationships,
        issues,
        alternatives,
        alternative_search,
        orphan_suggestions,
        rejected_confirmations,
        profile_snapshot,
    }
}

fn target_location(kind: Option<&ContentKind>, datapack_world: Option<&str>) -> TargetLocationDto {
    match kind {
        Some(ContentKind::Mod) => TargetLocationDto {
            bucket: "mods".into(),
            path_label: "mods/".into(),
            requires_world: false,
        },
        Some(ContentKind::ResourcePack) => TargetLocationDto {
            bucket: "resourcepacks".into(),
            path_label: "resourcepacks/".into(),
            requires_world: false,
        },
        Some(ContentKind::ShaderPack) => TargetLocationDto {
            bucket: "shaderpacks".into(),
            path_label: "shaderpacks/".into(),
            requires_world: false,
        },
        Some(ContentKind::DataPack) => match datapack_world {
            Some(world) => TargetLocationDto {
                bucket: "datapacks".into(),
                path_label: format!("saves/{world}/datapacks/"),
                requires_world: false,
            },
            None => TargetLocationDto {
                bucket: "datapacks".into(),
                path_label: "saves/<world>/datapacks/".into(),
                requires_world: true,
            },
        },
        Some(ContentKind::World) => TargetLocationDto {
            bucket: "saves".into(),
            path_label: "saves/".into(),
            requires_world: false,
        },
        _ => TargetLocationDto {
            bucket: "unknown".into(),
            path_label: "unknown".into(),
            requires_world: false,
        },
    }
}

fn project_action(
    action: &ReconciledAction,
    target_location: TargetLocationDto,
) -> ReconciledActionDto {
    let mut proposed_kind = None;
    let mut version_order = None;
    let mut replace_reason = None;
    let mut remove_reason = None;
    let mut conflict_reasons = Vec::new();

    let kind = match &action.kind {
        ReconciledActionKind::Install => "install",
        ReconciledActionKind::Keep => "keep",
        ReconciledActionKind::Upgrade { order } => {
            version_order = Some(version_order_code(order).to_owned());
            "upgrade"
        }
        ReconciledActionKind::Downgrade { order } => {
            version_order = Some(version_order_code(order).to_owned());
            "downgrade"
        }
        ReconciledActionKind::Replace { reason, order } => {
            replace_reason = Some(replace_reason_code(*reason).to_owned());
            version_order = Some(version_order_code(order).to_owned());
            "replace"
        }
        ReconciledActionKind::Remove { reason } => {
            remove_reason = Some(remove_reason_code(*reason).to_owned());
            "remove"
        }
        ReconciledActionKind::Manual { .. } => "manual",
        ReconciledActionKind::RequiresConfirmation { proposed } => {
            match proposed {
                ProposedAction::Upgrade { order } => {
                    proposed_kind = Some("upgrade".into());
                    version_order = Some(version_order_code(order).to_owned());
                }
                ProposedAction::Downgrade { order } => {
                    proposed_kind = Some("downgrade".into());
                    version_order = Some(version_order_code(order).to_owned());
                }
                ProposedAction::Replace { reason, order } => {
                    proposed_kind = Some("replace".into());
                    replace_reason = Some(replace_reason_code(*reason).to_owned());
                    version_order = Some(version_order_code(order).to_owned());
                }
                ProposedAction::Remove { reason } => {
                    proposed_kind = Some("remove".into());
                    remove_reason = Some(remove_reason_code(*reason).to_owned());
                }
                ProposedAction::Manual { .. } => {
                    proposed_kind = Some("manual".into());
                }
            }
            "requires_confirmation"
        }
        ReconciledActionKind::Conflict { reasons } => {
            conflict_reasons = reasons
                .iter()
                .map(|r| conflict_reason_code(*r).to_owned())
                .collect();
            "conflict"
        }
        ReconciledActionKind::Unavailable => "unavailable",
    };

    ReconciledActionDto {
        kind: kind.to_owned(),
        proposed_kind,
        version_order,
        replace_reason,
        remove_reason,
        conflict_reasons,
        target_location,
        installed: action.installed.as_ref().map(InstalledArtifactDto::from),
        target: action.target.as_ref().map(SelectionDto::from),
        target_filename: action.target_file.as_ref().map(|f| f.filename.clone()),
        target_size_bytes: action.target_file.as_ref().and_then(|f| f.size_bytes),
        target_version_number: action.target_version_number.clone(),
        target_provenance: action
            .target_file
            .as_ref()
            .map(|f| PublicProvenanceDto::from(&f.provenance)),
        selected_by_user: action.selected_by_user,
        causes: action
            .causes
            .iter()
            .map(|c| action_cause_code(*c).to_owned())
            .collect(),
        confirmation: action
            .confirmation
            .as_ref()
            .map(ConfirmationRequirementDto::from),
        confirmed: action.confirmed,
        reverse_impact: action
            .reverse_impact
            .as_ref()
            .map(ReverseDependencyImpactDto::from),
        manual_download: action.manual_download.as_ref().map(ManualDownloadDto::from),
    }
}

fn is_selectable_edge(role: EdgeRole, row: &AssessedRelationship) -> bool {
    if row.target.project.is_none() && row.target.artifact.is_none()
        || row.identity_reason.as_deref() == Some("ambiguous_title")
        || matches!(
            row.kind_status,
            EvidenceStatus::Unknown | EvidenceStatus::Contradictory
        )
    {
        return false;
    }
    match role {
        EdgeRole::Advisory => {
            matches!(row.kind, RelationKind::Optional | RelationKind::Recommended)
        }
        EdgeRole::Inferred => {
            matches!(
                row.kind,
                RelationKind::Required
                    | RelationKind::Optional
                    | RelationKind::Recommended
                    | RelationKind::Addon
            ) && row.existence == EvidenceStatus::Inferred
        }
        _ => false,
    }
}

fn project_issue(issue: &Issue) -> PreviewIssueDto {
    let detail = match &issue.problem {
        Problem::SourceExcluded(source) => Some(source_name(*source).to_owned()),
        Problem::ChannelExcluded(Some(ch)) => Some(channel_name(ch)),
        Problem::DuplicateModId { mod_id, .. } => Some(mod_id.clone()),
        Problem::Limit(limit) => Some(limit_code(*limit).to_owned()),
        Problem::ArtifactCompatibility(assessment) => {
            Some(compat_state_code(assessment.state).to_owned())
        }
        _ => None,
    };
    PreviewIssueDto {
        code: problem_code(&issue.problem).to_owned(),
        root: issue.root.as_ref().map(SelectionDto::from),
        detail,
    }
}

fn project_alternative(alt: &Alternative) -> AlternativeDto {
    let change = match &alt.change {
        AlternativeChange::ReplaceRoot { from, to } => AlternativeChangeDto::ReplaceRoot {
            from: SelectionDto::from(from),
            to: SelectionDto::from(to),
        },
        AlternativeChange::SelectDependency { from, to } => {
            AlternativeChangeDto::SelectDependency {
                from: from.as_ref().map(SelectionDto::from),
                to: SelectionDto::from(to),
            }
        }
        AlternativeChange::OmitRelationship(choice) => AlternativeChangeDto::OmitRelationship {
            choice: RelationshipChoiceDto::from(choice),
        },
    };
    AlternativeDto {
        change,
        resolves_count: alt.resolves.len(),
        files: alt.files.iter().map(SelectionDto::from).collect(),
        manual_downloads: alt
            .manual_downloads
            .iter()
            .map(ManualDownloadDto::from)
            .collect(),
    }
}

fn format_subject(subject: &Subject) -> String {
    match subject {
        Subject::Project(id) => format!("project:{}", format_source_id(&id.0)),
        Subject::Version(id) => format!("version:{}", format_source_id(&id.0)),
        Subject::File(id) => format!(
            "file:{}/{}",
            format_source_id(&id.version.0),
            id.external_file.as_str()
        ),
    }
}

fn format_source_id(id: &SourceId) -> String {
    match id {
        SourceId::Modrinth(k) => format!("modrinth:{}", k.as_str()),
        SourceId::Curseforge(n) => format!("curseforge:{}", n.get()),
        SourceId::Local(k) => format!("local:{}", k.as_str()),
    }
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::Modrinth => "modrinth",
        Source::Curseforge => "curseforge",
        Source::Local => "local",
    }
}

fn channel_name(channel: &ReleaseChannel) -> String {
    match channel {
        ReleaseChannel::Release => "release".into(),
        ReleaseChannel::Beta => "beta".into(),
        ReleaseChannel::Alpha => "alpha".into(),
        ReleaseChannel::Other(other) => other.clone(),
    }
}

fn edge_role_code(role: EdgeRole) -> &'static str {
    match role {
        EdgeRole::Required => "required",
        EdgeRole::Runtime => "runtime",
        EdgeRole::Incompatible => "incompatible",
        EdgeRole::Advisory => "advisory",
        EdgeRole::Inferred => "inferred",
        EdgeRole::Uncertain => "uncertain",
    }
}

fn compat_state_code(state: CompatState) -> &'static str {
    match state {
        CompatState::CompatibleMetadata => "compatible_metadata",
        CompatState::Unknown => "unknown",
        CompatState::PotentialConflict => "potential_conflict",
        CompatState::Incompatible => "incompatible",
    }
}

fn compat_field_code(field: CompatField) -> &'static str {
    match field {
        CompatField::ContentKind => "content_kind",
        CompatField::GameVersion => "game_version",
        CompatField::Loader => "loader",
        CompatField::LoaderVersion => "loader_version",
        CompatField::Java => "java",
        CompatField::Side => "side",
        CompatField::ModIds => "mod_ids",
    }
}

fn compat_code_name(code: CompatCode) -> &'static str {
    match code {
        CompatCode::MissingMetadata => "missing_metadata",
        CompatCode::MissingEnvironment => "missing_environment",
        CompatCode::Unsupported => "unsupported",
        CompatCode::ConflictingMetadata => "conflicting_metadata",
        CompatCode::Mismatch => "mismatch",
    }
}

fn version_order_code(order: &VersionOrder) -> &'static str {
    match order {
        VersionOrder::Upgrade => "upgrade",
        VersionOrder::Downgrade => "downgrade",
        VersionOrder::Same => "same",
        VersionOrder::Indeterminate(VersionOrderUncertainty::MissingVersionNumber) => {
            "indeterminate_missing_version"
        }
        VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat) => {
            "indeterminate_unsupported_format"
        }
        VersionOrder::Indeterminate(VersionOrderUncertainty::EquivalentPrecedence) => {
            "indeterminate_equivalent_precedence"
        }
        VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedLoaderScheme) => {
            "indeterminate_unsupported_loader"
        }
    }
}

fn replace_reason_code(reason: ReplaceReason) -> &'static str {
    match reason {
        ReplaceReason::UserSelection => "user_selection",
        ReplaceReason::DependencyConflict => "dependency_conflict",
        ReplaceReason::PolicyReplacement => "policy_replacement",
        ReplaceReason::FileChanged => "file_changed",
        ReplaceReason::SourceSwitch => "source_switch",
        ReplaceReason::IndeterminateOrder => "indeterminate_order",
    }
}

fn remove_reason_code(reason: RemoveReason) -> &'static str {
    match reason {
        RemoveReason::UserRequested => "user_requested",
    }
}

fn conflict_reason_code(reason: ConflictReason) -> &'static str {
    match reason {
        ConflictReason::RequiredByInstalledDependents => "required_by_installed_dependents",
        ConflictReason::ProtectedFileConflict => "protected_file_conflict",
        ConflictReason::VersionConflict => "version_conflict",
        ConflictReason::IncompatibleArtifact => "incompatible_artifact",
        ConflictReason::AmbiguousIdentity => "ambiguous_identity",
        ConflictReason::UnresolvedDependency => "unresolved_dependency",
    }
}

fn action_cause_code(cause: ActionCause) -> &'static str {
    match cause {
        ActionCause::UserSelection => "user_selection",
        ActionCause::RequiredDependency => "required_dependency",
        ActionCause::CompatibleInstalledPreserved => "compatible_installed_preserved",
        ActionCause::ProtectedInstalledPreserved => "protected_installed_preserved",
        ActionCause::VersionUpgrade => "version_upgrade",
        ActionCause::VersionDowngrade => "version_downgrade",
        ActionCause::ConflictingDependencyReplacement => "conflicting_dependency_replacement",
        ActionCause::PolicyReplacement => "policy_replacement",
        ActionCause::UserRequestedRemoval => "user_requested_removal",
        ActionCause::ManualDownloadRequired => "manual_download_required",
        ActionCause::ConfirmationRequired => "confirmation_required",
        ActionCause::UnresolvedConflict => "unresolved_conflict",
        ActionCause::ArtifactUnavailable => "artifact_unavailable",
    }
}

fn manual_reason_code(reason: ManualReason) -> &'static str {
    match reason {
        ManualReason::DistributionRestricted => "distribution_restricted",
        ManualReason::SourcePolicyUnverified => "source_policy_unverified",
        ManualReason::DirectUrlMissing => "direct_url_missing",
        ManualReason::DirectUrlRejected => "direct_url_rejected",
        ManualReason::AutomaticDownloadUnavailable => "automatic_download_unavailable",
    }
}

fn confirmation_reason_code(reason: ConfirmationReason) -> &'static str {
    match reason {
        ConfirmationReason::PinnedVersion => "pinned_version",
        ConfirmationReason::PinnedFile => "pinned_file",
        ConfirmationReason::ManualFile => "manual_file",
        ConfirmationReason::UnknownOrigin => "unknown_origin",
        ConfirmationReason::LocallyModified => "locally_modified",
        ConfirmationReason::UntrackedFile => "untracked_file",
        ConfirmationReason::IndeterminateVersionOrder => "indeterminate_version_order",
        ConfirmationReason::IncompleteReverseDependencies => "incomplete_reverse_dependencies",
        ConfirmationReason::SourceSwitch => "source_switch",
    }
}

fn confirmation_rejection_code(reason: ConfirmationRejection) -> &'static str {
    match reason {
        ConfirmationRejection::StaleRevision => "stale_revision",
        ConfirmationRejection::StaleSnapshot => "stale_snapshot",
        ConfirmationRejection::ActionMismatch => "action_mismatch",
    }
}

fn reverse_coverage_code(coverage: ReverseDependencyCoverage) -> &'static str {
    match coverage {
        ReverseDependencyCoverage::Complete => "complete",
        ReverseDependencyCoverage::Partial => "partial",
        ReverseDependencyCoverage::Unavailable => "unavailable",
    }
}

fn dependent_kind_code(kind: DependentKind) -> &'static str {
    match kind {
        DependentKind::DirectRequired => "direct_required",
        DependentKind::TransitiveRequired => "transitive_required",
        DependentKind::VersionConstraintMismatch => "version_constraint_mismatch",
        DependentKind::ExplicitIncompatibility => "explicit_incompatibility",
        DependentKind::OptionalConstraintMismatch => "optional_constraint_mismatch",
    }
}

fn coverage_gap_code(reason: &CoverageGapReason) -> &'static str {
    match reason {
        CoverageGapReason::UnknownOrigin => "unknown_origin",
        CoverageGapReason::UntrackedWithoutMetadata => "untracked_without_metadata",
        CoverageGapReason::LocallyModifiedMetadata => "locally_modified_metadata",
        CoverageGapReason::SourceExcluded(_) => "source_excluded",
        CoverageGapReason::MetadataUnavailable(_) => "metadata_unavailable",
        CoverageGapReason::UncertainRelationship(_) => "uncertain_relationship",
    }
}

fn limit_code(limit: Limit) -> &'static str {
    match limit {
        Limit::Depth => "depth",
        Limit::Nodes => "nodes",
        Limit::Edges => "edges",
        Limit::Requests => "requests",
        Limit::Payload => "payload",
        Limit::Passes => "passes",
        Limit::Alternatives => "alternatives",
        Limit::Time => "time",
    }
}

fn problem_code(problem: &Problem) -> &'static str {
    match problem {
        Problem::SourceExcluded(_) => "source_excluded",
        Problem::ChannelExcluded(_) => "channel_excluded",
        Problem::AutomaticDownloadForbidden => "automatic_download_forbidden",
        Problem::DownloadAccessUnknown => "download_access_unknown",
        Problem::UnresolvedRelationshipSelection => "unresolved_relationship_selection",
        Problem::MissingVersion => "missing_version",
        Problem::MissingFile => "missing_file",
        Problem::FileUnavailable => "file_unavailable",
        Problem::AmbiguousFile => "ambiguous_file",
        Problem::AmbiguousIdentity => "ambiguous_identity",
        Problem::UnresolvedTarget => "unresolved_target",
        Problem::UnknownRelationKind => "unknown_relation_kind",
        Problem::IncompleteVersionList => "incomplete_version_list",
        Problem::GameVersionMismatch => "game_version_mismatch",
        Problem::LoaderMismatch => "loader_mismatch",
        Problem::UnknownCompatibility => "unknown_compatibility",
        Problem::UnsupportedConstraint => "unsupported_constraint",
        Problem::UnknownDependencySide => "unknown_dependency_side",
        Problem::RuntimeConstraint { .. } => "runtime_constraint",
        Problem::PinnedConflict { .. } => "pinned_conflict",
        Problem::ArtifactCompatibility(_) => "artifact_compatibility",
        Problem::VersionConstraint { .. } => "version_constraint",
        Problem::OptionalConstraint { .. } => "optional_constraint",
        Problem::DuplicateModId { .. } => "duplicate_mod_id",
        Problem::ConflictingEvidence => "conflicting_evidence",
        Problem::VersionConflict { .. } => "version_conflict",
        Problem::Incompatible { .. } => "incompatible",
        Problem::Provider(_) => "provider_error",
        Problem::Limit(_) => "limit_exceeded",
    }
}

// Keep unused-import-free even if Assessment is only accessed via GraphAssessment.
const _: fn(&Assessment) = |_| {};

#[cfg(test)]
mod tests;
