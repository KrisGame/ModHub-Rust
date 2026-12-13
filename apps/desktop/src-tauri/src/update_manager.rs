//! Update Manager (DEP-09, §13.3) and Profile Environment Migration planner
//! (PROF-05) built directly on top of `ContentProvider`, `Matching Engine`,
//! `ProfileSnapshotService`, `Compatibility Engine`, `Resolver`, `InstallPlan`,
//! `DownloadManager`, `InstallEngine`, and `Recovery Engine`.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

use modhub::{
    dependencies::{
        compatibility::{
            Environment, Inputs, Metadata as CompatMetadata, Side, State as CompatState, Subject,
            assess,
            versions::{VersionOrder, compare_versions},
        },
        graph::Selection,
        resolver::{
            ResolveLimits, ResolveRequest, Resolver,
            preview::{
                ActionConfirmation, FreshnessSnapshot, InstallPlan, InstallationPolicy,
                InstalledOrigin, PinMode, PlanStatus, ReconciledActionKind, ReconciliationRequest,
                RelationshipChoice, RemovalRequest, SnapshotIntegrity, build_context_state_digest,
            },
        },
    },
    error::{AppError, ErrorCode},
    install::InstallTransactionView,
    jobs::JobManager,
    lockfile::{ProfileInstalledEntry, ProfileInstalledSnapshot, SnapshotWarning},
    matching::{CanonicalProjectId, catalog::Membership},
    profiles::{ProfileId, ProfileLoader, ProfileState},
    providers::{
        Capabilities, Category, ContentKind, ContentProvider, Dependency, DownloadAccess,
        ExternalKey, File, FileHash, FileId, GameVersion, Loader, Page, PageRequest, Project,
        ProjectId, ProjectMember, ProviderFuture, ReleaseChannel, SearchRequest, Source,
        SourceError, Version, VersionDetails, VersionId, VersionReadScope,
    },
    updates::{
        EnvironmentComparison, IgnoredVersionEntry, MigrationChangeSummary, MigrationDecision,
        MigrationDecisionKind, MigrationEntryDecision, MigrationItemAssessment,
        MigrationItemStatus, MigrationReasonCode, ProfileBackupSummary, ProfileUpdateCheckReport,
        UpdateBlockReason, UpdateCheckEntry, UpdateCheckSummary, UpdateItemStatus,
        UpdateManualRouteView, UpdatePlanChangeSummary, UpdateProtection, UpdateScope,
        VersionDiffView, WorldAndConfigSafetyNotice, manual_reason_label, validate_entry_key,
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, Semaphore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    install_engine::{
        ExecuteInstallRequest, InstallEngine, InstallPlanContext, ProfileMigrationTarget,
    },
    preview::{
        ConfirmationTokenDto, FreshnessSnapshotDto, InstallPlanDto, PreviewPolicyInput,
        RelationshipChoiceDto, SideInput, parse_confirmations, parse_freshness_snapshot,
        parse_installation_policy, profile_loader_to_provider_loader, project_plan, safe_text,
        valid_external_key, valid_source_id, valid_world_name, validate_relationship_choice,
    },
    storage::{Storage, profile_snapshot::ResolvedProfileSnapshot},
};

const MAX_CONCURRENT_PROVIDER_CALLS: usize = 4;
const MAX_CACHED_PLANS: usize = 8;
const MAX_VERSIONS_PER_PROJECT: usize = 2_048;

// ============================================================================
// IPC Request / Response DTOs
// ============================================================================

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckUpdatesRequest {
    pub profile_id: Uuid,
    #[serde(default)]
    pub entry_keys: Option<Vec<String>>,
    #[serde(default)]
    pub policy: PreviewPolicyInput,
    #[serde(default)]
    pub ignored_versions: Vec<IgnoredVersionEntry>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<SideInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateTargetOverride {
    pub entry_key: String,
    pub project: ProjectId,
    pub version: VersionId,
    #[serde(default)]
    pub file: Option<FileId>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanUpdatesRequest {
    pub revision: Uuid,
    pub profile_id: Uuid,
    pub scope: UpdateScope,
    #[serde(default)]
    pub policy: PreviewPolicyInput,
    #[serde(default)]
    pub ignored_versions: Vec<IgnoredVersionEntry>,
    #[serde(default)]
    pub target_overrides: Vec<UpdateTargetOverride>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<SideInput>,
    #[serde(default)]
    pub datapack_world: Option<String>,
    #[serde(default)]
    pub relationship_choices: Vec<RelationshipChoiceDto>,
    #[serde(default)]
    pub confirmations: Vec<ConfirmationTokenDto>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UpdatePlanPreviewDto {
    pub revision: Uuid,
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: String,
    pub can_apply: bool,
    pub blocked_reasons: Vec<String>,
    pub check: ProfileUpdateCheckReport,
    pub summary: UpdatePlanChangeSummary,
    pub plan: InstallPlanDto,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileMigrationRequest {
    pub revision: Uuid,
    pub profile_id: Uuid,
    pub target_game_version: String,
    pub target_loader: ProfileLoader,
    #[serde(default)]
    pub target_loader_version: Option<String>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<SideInput>,
    #[serde(default)]
    pub datapack_world: Option<String>,
    #[serde(default)]
    pub policy: PreviewPolicyInput,
    #[serde(default)]
    pub decisions: Vec<MigrationEntryDecision>,
    #[serde(default)]
    pub relationship_choices: Vec<RelationshipChoiceDto>,
    #[serde(default)]
    pub confirmations: Vec<ConfirmationTokenDto>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ProfileMigrationPreviewDto {
    pub revision: Uuid,
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: String,
    pub environment_comparison: EnvironmentComparison,
    pub world_safety: WorldAndConfigSafetyNotice,
    pub items: Vec<MigrationItemAssessment>,
    pub summary: MigrationChangeSummary,
    pub warnings: Vec<String>,
    pub can_apply: bool,
    pub blocked_reasons: Vec<String>,
    pub plan: InstallPlanDto,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyPlannedActionRequest {
    pub profile_id: Uuid,
    pub plan_revision: Uuid,
    pub expected_freshness: FreshnessSnapshotDto,
}

// ============================================================================
// Operation-scoped deduplicating ContentProvider cache
// ============================================================================

type VersionsCacheMap =
    BTreeMap<(ProjectId, String), Arc<OnceCell<Result<Page<Version>, SourceError>>>>;
type DetailsCacheMap = BTreeMap<VersionId, Arc<OnceCell<Result<Arc<VersionDetails>, SourceError>>>>;
type ProjectsCacheMap = BTreeMap<ProjectId, Arc<OnceCell<Result<Project, SourceError>>>>;

struct CachingContentProvider {
    inner: Arc<dyn ContentProvider>,
    semaphore: Arc<Semaphore>,
    versions_cache: AsyncMutex<VersionsCacheMap>,
    details_cache: AsyncMutex<DetailsCacheMap>,
    project_cache: AsyncMutex<ProjectsCacheMap>,
}

impl CachingContentProvider {
    fn new(inner: Arc<dyn ContentProvider>, semaphore: Arc<Semaphore>) -> Self {
        Self {
            inner,
            semaphore,
            versions_cache: AsyncMutex::new(BTreeMap::new()),
            details_cache: AsyncMutex::new(BTreeMap::new()),
            project_cache: AsyncMutex::new(BTreeMap::new()),
        }
    }

    async fn load_all_versions(
        &self,
        project: &ProjectId,
        cancel: &CancellationToken,
    ) -> Result<Arc<[Version]>, SourceError> {
        let mut page = match self.inner.capabilities().version_pagination {
            modhub::providers::Pagination::Unpaged => PageRequest::Unpaged,
            modhub::providers::Pagination::Offset { max_limit, .. } => PageRequest::Offset {
                offset: 0,
                limit: std::num::NonZeroU32::new(50).unwrap().min(max_limit),
            },
            modhub::providers::Pagination::Cursor { max_limit } => PageRequest::Cursor {
                after: None,
                limit: std::num::NonZeroU32::new(50).unwrap().min(max_limit),
            },
        };
        let mut seen_pages = Vec::new();
        let mut by_id = BTreeMap::<VersionId, Version>::new();
        loop {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            if seen_pages.contains(&page) {
                return Err(SourceError::InvalidResponse);
            }
            seen_pages.push(page.clone());
            let page_res = self.versions(project.clone(), page, cancel.clone()).await?;
            if by_id.len().saturating_add(page_res.items.len()) > MAX_VERSIONS_PER_PROJECT {
                return Err(SourceError::LocalLimitExceeded);
            }
            for item in page_res.items {
                if item.project != *project {
                    return Err(SourceError::InvalidResponse);
                }
                by_id.insert(item.id.clone(), item);
            }
            match page_res.continuation {
                modhub::providers::Continuation::Next { page: next } => page = next,
                modhub::providers::Continuation::End => break,
                modhub::providers::Continuation::Unknown
                | modhub::providers::Continuation::LimitReached => {
                    return Err(SourceError::Unavailable);
                }
            }
        }
        let mut list: Vec<Version> = by_id.into_values().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list.into())
    }

    async fn load_details_cached(
        &self,
        version_id: &VersionId,
        cancel: &CancellationToken,
    ) -> Result<Arc<VersionDetails>, SourceError> {
        let cell = {
            let mut guard = self.details_cache.lock().await;
            guard
                .entry(version_id.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let res = cell
            .get_or_try_init(|| async {
                if cancel.is_cancelled() {
                    return Err(SourceError::Cancelled);
                }
                let _permit = self
                    .semaphore
                    .acquire()
                    .await
                    .map_err(|_| SourceError::Cancelled)?;
                let mut scope = VersionReadScope::default();
                let outcome = self
                    .inner
                    .version_details(version_id.clone(), &mut scope, cancel.clone())
                    .await;
                match outcome {
                    Ok(details) => Ok(Ok(Arc::new(details))),
                    Err(SourceError::Cancelled) => Err(SourceError::Cancelled),
                    Err(err) => Ok(Err(err)),
                }
            })
            .await;
        match res {
            Ok(Ok(arc)) => Ok(Arc::clone(arc)),
            Ok(Err(err)) => Err(err.clone()),
            Err(err) => Err(err),
        }
    }
}

impl ContentProvider for CachingContentProvider {
    fn project_description(
        &self,
        id: ProjectId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        self.inner.project_description(id, cancel)
    }

    fn project_members(
        &self,
        id: ProjectId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<ProjectMember>> {
        self.inner.project_members(id, cancel)
    }

    fn file_changelog(
        &self,
        id: ProjectId,
        version: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        self.inner.file_changelog(id, version, cancel)
    }

    fn source(&self) -> Source {
        self.inner.source()
    }

    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }

    fn search(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        self.inner.search(request, cancel)
    }

    fn project(&self, id: ProjectId, cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async move {
            let cell = {
                let mut guard = self.project_cache.lock().await;
                guard
                    .entry(id.clone())
                    .or_insert_with(|| Arc::new(OnceCell::new()))
                    .clone()
            };
            let res = cell
                .get_or_try_init(|| async {
                    if cancel.is_cancelled() {
                        return Err(SourceError::Cancelled);
                    }
                    let _permit = self
                        .semaphore
                        .acquire()
                        .await
                        .map_err(|_| SourceError::Cancelled)?;
                    match self.inner.project(id, cancel).await {
                        Ok(p) => Ok(Ok(p)),
                        Err(SourceError::Cancelled) => Err(SourceError::Cancelled),
                        Err(err) => Ok(Err(err)),
                    }
                })
                .await;
            match res {
                Ok(Ok(p)) => Ok(p.clone()),
                Ok(Err(err)) => Err(err.clone()),
                Err(err) => Err(err),
            }
        })
    }

    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            let page_key = format!("{page:?}");
            let cell = {
                let mut guard = self.versions_cache.lock().await;
                guard
                    .entry((id.clone(), page_key))
                    .or_insert_with(|| Arc::new(OnceCell::new()))
                    .clone()
            };
            let res = cell
                .get_or_try_init(|| async {
                    if cancel.is_cancelled() {
                        return Err(SourceError::Cancelled);
                    }
                    let _permit = self
                        .semaphore
                        .acquire()
                        .await
                        .map_err(|_| SourceError::Cancelled)?;
                    match self.inner.versions(id, page, cancel).await {
                        Ok(p) => Ok(Ok(p)),
                        Err(SourceError::Cancelled) => Err(SourceError::Cancelled),
                        Err(err) => Ok(Err(err)),
                    }
                })
                .await;
            match res {
                Ok(Ok(p)) => Ok(p.clone()),
                Ok(Err(err)) => Err(err.clone()),
                Err(err) => Err(err),
            }
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            let details = self.load_details_cached(&id, &cancel).await?;
            Ok(VersionDetails {
                version: details.version.clone(),
                files: details.files.clone(),
                dependencies: details.dependencies.clone(),
            })
        })
    }

    fn files(&self, id: VersionId, cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        self.inner.files(id, cancel)
    }

    fn dependencies(
        &self,
        id: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        self.inner.dependencies(id, cancel)
    }

    fn categories(&self, cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        self.inner.categories(cancel)
    }

    fn resolve_hash(
        &self,
        hash: FileHash,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        self.inner.resolve_hash(hash, cancel)
    }

    fn dependents(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        self.inner.dependents(id, page, cancel)
    }

    fn download_metadata(&self, id: FileId, cancel: CancellationToken) -> ProviderFuture<'_, File> {
        self.inner.download_metadata(id, cancel)
    }
}

// ============================================================================
// UpdateService (job orchestration, cached plans, execution via InstallEngine)
// ============================================================================

struct CachedPlanEntry {
    profile_id: ProfileId,
    plan: InstallPlan,
    context: InstallPlanContext,
}

#[derive(Default)]
struct ActivePlanning {
    active_cancels: BTreeMap<Uuid, CancellationToken>,
    cached_plans: VecDeque<CachedPlanEntry>,
}

#[derive(Clone)]
pub(crate) struct UpdateService {
    state: Arc<Mutex<ActivePlanning>>,
    shutdown: CancellationToken,
}

impl UpdateService {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ActivePlanning::default())),
            shutdown: CancellationToken::new(),
        }
    }

    pub(crate) fn cancel_plan(&self, revision: Uuid) -> bool {
        let mut guard = self.state.lock().unwrap();
        if let Some(cancel) = guard.active_cancels.remove(&revision) {
            cancel.cancel();
            true
        } else {
            false
        }
    }

    pub(crate) fn shutdown(&self) {
        self.shutdown.cancel();
        let mut guard = self.state.lock().unwrap();
        for (_, cancel) in std::mem::take(&mut guard.active_cancels) {
            cancel.cancel();
        }
    }

    fn register_cancel(&self, revision: Uuid) -> CancellationToken {
        let token = self.shutdown.child_token();
        let mut guard = self.state.lock().unwrap();
        if let Some(prev) = guard.active_cancels.insert(revision, token.clone()) {
            prev.cancel();
        }
        token
    }

    fn finish_cancel(&self, revision: Uuid) {
        let mut guard = self.state.lock().unwrap();
        guard.active_cancels.remove(&revision);
    }

    fn store_cached_plan(
        &self,
        profile_id: ProfileId,
        plan: InstallPlan,
        context: InstallPlanContext,
    ) {
        let mut guard = self.state.lock().unwrap();
        guard.cached_plans.retain(|entry| {
            !(entry.profile_id == profile_id && entry.plan.revision() == plan.revision())
        });
        if guard.cached_plans.len() >= MAX_CACHED_PLANS {
            guard.cached_plans.pop_front();
        }
        guard.cached_plans.push_back(CachedPlanEntry {
            profile_id,
            plan,
            context,
        });
    }

    fn take_verified_cached_plan(
        &self,
        profile_id: ProfileId,
        plan_revision: Uuid,
        require_migration: bool,
        expected_freshness: &FreshnessSnapshot,
        op: &'static str,
    ) -> Result<(InstallPlan, InstallPlanContext), AppError> {
        let mut guard = self.state.lock().unwrap();
        let pos = guard
            .cached_plans
            .iter()
            .position(|e| e.profile_id == profile_id && e.plan.revision() == plan_revision)
            .ok_or_else(|| AppError::new(ErrorCode::PlanStale, op))?;
        {
            let entry = &guard.cached_plans[pos];
            if entry.context.migration.is_some() != require_migration
                || entry.plan.freshness() != expected_freshness
            {
                return Err(AppError::new(ErrorCode::PlanStale, op));
            }
        }
        let entry = guard
            .cached_plans
            .remove(pos)
            .ok_or_else(|| AppError::new(ErrorCode::PlanStale, op))?;
        Ok((entry.plan, entry.context))
    }

    pub(crate) async fn check_profile_updates(
        &self,
        request: CheckUpdatesRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: &Storage,
        jobs: &JobManager,
    ) -> Result<ProfileUpdateCheckReport, AppError> {
        const OP: &str = "check_profile_updates";
        let validated = ValidatedCheckUpdates::validate(request, OP)?;
        let cancel = self.shutdown.child_token();
        let _ = jobs; // Reserved for async job tracking when invoked with JobManager
        let cache_providers = wrap_providers(&providers);
        let (report, _) = check_updates_internal(
            &validated,
            &cache_providers,
            &memberships,
            storage,
            &cancel,
            OP,
        )
        .await?;
        Ok(report)
    }

    pub(crate) async fn plan_profile_updates(
        &self,
        request: PlanUpdatesRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: &Storage,
        jobs: &JobManager,
    ) -> Result<UpdatePlanPreviewDto, AppError> {
        const OP: &str = "plan_profile_updates";
        let validated = ValidatedPlanUpdates::validate(request, OP)?;
        let rev = validated.revision;
        let cancel = self.register_cancel(rev);
        let result = self
            .plan_updates_inner(
                validated,
                providers,
                memberships,
                storage,
                jobs,
                &cancel,
                OP,
            )
            .await;
        self.finish_cancel(rev);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn plan_updates_inner(
        &self,
        validated: ValidatedPlanUpdates,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: &Storage,
        _jobs: &JobManager,
        cancel: &CancellationToken,
        op: &'static str,
    ) -> Result<UpdatePlanPreviewDto, AppError> {
        let rev = validated.revision;
        let cache_providers = wrap_providers(&providers);

        let check_req = ValidatedCheckUpdates {
            profile_id: validated.profile_id,
            entry_keys: None,
            policy: validated.policy.clone(),
            ignored_versions: validated.ignored_versions.clone(),
            java_version: validated.java_version.clone(),
            side: validated.side,
        };
        let (check, resolved) = check_updates_internal(
            &check_req,
            &cache_providers,
            &memberships,
            storage,
            cancel,
            op,
        )
        .await?;

        let mut selected_roots: Vec<Selection> = Vec::new();
        let mut selected_keys: BTreeSet<String> = BTreeSet::new();
        let mut blocked_reasons: Vec<String> = Vec::new();

        let entry_by_key: BTreeMap<&str, &UpdateCheckEntry> = check
            .entries
            .iter()
            .map(|e| (e.entry_key.as_str(), e))
            .collect();

        match &validated.scope {
            UpdateScope::Single { entry_key } => {
                let entry = entry_by_key
                    .get(entry_key.as_str())
                    .copied()
                    .ok_or_else(|| AppError::invalid_request(op))?;
                selected_keys.insert(entry.entry_key.clone());
                if let Some(ov) = validated.target_overrides.get(entry_key) {
                    selected_roots.push(ov.clone());
                } else if let Some(cand) = &entry.candidate {
                    selected_roots.push(Selection {
                        project: cand.candidate_project.clone(),
                        version: cand.candidate_version_id.clone(),
                        file: Some(cand.candidate_file_id.clone()),
                    });
                } else if let Some(reason) = entry.block_reason {
                    blocked_reasons.push(block_reason_code(reason).to_owned());
                } else {
                    blocked_reasons.push("up_to_date".to_owned());
                }
            }
            UpdateScope::Selected { entry_keys } => {
                for key in entry_keys {
                    let entry = entry_by_key
                        .get(key.as_str())
                        .copied()
                        .ok_or_else(|| AppError::invalid_request(op))?;
                    if !selected_keys.insert(entry.entry_key.clone()) {
                        continue;
                    }
                    if let Some(ov) = validated.target_overrides.get(key) {
                        selected_roots.push(ov.clone());
                    } else if let Some(cand) = &entry.candidate {
                        selected_roots.push(Selection {
                            project: cand.candidate_project.clone(),
                            version: cand.candidate_version_id.clone(),
                            file: Some(cand.candidate_file_id.clone()),
                        });
                    } else if let Some(reason) = entry.block_reason {
                        blocked_reasons.push(block_reason_code(reason).to_owned());
                    }
                }
            }
            UpdateScope::AllEligible => {
                for entry in &check.entries {
                    if entry.status == UpdateItemStatus::UpdateAvailable
                        && entry.auto_selectable
                        && let Some(cand) = &entry.candidate
                    {
                        selected_keys.insert(entry.entry_key.clone());
                        selected_roots.push(Selection {
                            project: cand.candidate_project.clone(),
                            version: cand.candidate_version_id.clone(),
                            file: Some(cand.candidate_file_id.clone()),
                        });
                    }
                }
            }
        }

        let (mut plan, mut profile_snapshot, project_kinds) = resolve_reconciliation_with_anchor(
            rev,
            &resolved,
            None,
            &selected_roots,
            &[],
            &BTreeSet::new(),
            &validated.policy,
            &validated.relationship_choices,
            &validated.confirmations,
            validated.java_version.clone(),
            validated.side,
            validated.datapack_world.as_deref(),
            &cache_providers,
            &memberships,
            storage,
            cancel,
            op,
        )
        .await?;

        if profile_snapshot.stale {
            plan = plan.with_concurrent_change();
            blocked_reasons.push("concurrent_change_detected".to_owned());
        }
        if resolved.profile.state.is_busy() {
            blocked_reasons.push("profile_busy".to_owned());
        } else if resolved.profile.state == ProfileState::NeedsRepair {
            blocked_reasons.push("profile_needs_repair".to_owned());
        }

        let summary = summarize_update_plan(&plan);
        let has_mutating_action = plan.actions().iter().any(|a| {
            matches!(
                a.kind,
                ReconciledActionKind::Install
                    | ReconciledActionKind::Upgrade { .. }
                    | ReconciledActionKind::Downgrade { .. }
                    | ReconciledActionKind::Replace { .. }
                    | ReconciledActionKind::Remove { .. }
            )
        });
        if !has_mutating_action && blocked_reasons.is_empty() {
            blocked_reasons.push("no_applicable_updates".to_owned());
        }

        let plan_blocked = !plan_is_executable(&plan);
        if plan_blocked {
            collect_plan_block_reasons(&plan, &mut blocked_reasons);
        }
        blocked_reasons.sort();
        blocked_reasons.dedup();

        let can_apply = has_mutating_action
            && !plan_blocked
            && blocked_reasons.is_empty()
            && matches!(
                resolved.profile.state,
                ProfileState::Draft | ProfileState::Ready
            );

        let context = InstallPlanContext {
            pins: retained_pins(&plan),
            workspace: None,
            memberships,
            extra_metadata: BTreeMap::new(),
            extra_observations: Vec::new(),
            project_kinds: project_kinds.clone(),
            removals: Vec::new(),
            confirmations: validated.confirmations,
            datapack_world: validated.datapack_world.clone(),
            expected_profile_revision: Some(resolved.profile.revision),
            migration: None,
            disable_entry_keys: BTreeSet::new(),
        };
        let plan_dto = project_plan(
            &plan,
            &project_kinds,
            validated.datapack_world.as_deref(),
            Some(std::mem::replace(&mut profile_snapshot, resolved.snapshot)),
        );
        if can_apply {
            self.store_cached_plan(validated.profile_id, plan, context);
        }

        Ok(UpdatePlanPreviewDto {
            revision: rev,
            profile_id: validated.profile_id,
            profile_revision: resolved.profile.revision,
            snapshot_fingerprint: plan_dto.freshness.snapshot_fingerprint.clone(),
            can_apply,
            blocked_reasons,
            check,
            summary,
            plan: plan_dto,
        })
    }

    pub(crate) async fn apply_profile_updates(
        &self,
        request: ApplyPlannedActionRequest,
        engine: &InstallEngine,
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "apply_profile_updates";
        let (profile_id, expected_freshness) = validate_apply_request(&request, OP)?;
        let _ = engine.recover_profile(profile_id.as_uuid()).await?;
        let (plan, context) = self.take_verified_cached_plan(
            profile_id,
            request.plan_revision,
            false,
            &expected_freshness,
            OP,
        )?;
        let cancel = self.register_cancel(request.plan_revision);
        let result = engine
            .execute_plan(
                ExecuteInstallRequest {
                    profile_id: profile_id.as_uuid(),
                    plan,
                    context,
                },
                cancel,
            )
            .await;
        self.finish_cancel(request.plan_revision);
        result
    }

    pub(crate) async fn preview_profile_migration(
        &self,
        request: ProfileMigrationRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: &Storage,
        jobs: &JobManager,
    ) -> Result<ProfileMigrationPreviewDto, AppError> {
        const OP: &str = "preview_profile_migration";
        let validated = ValidatedMigrationRequest::validate(request, OP)?;
        let rev = validated.revision;
        let cancel = self.register_cancel(rev);
        let result = self
            .preview_migration_inner(
                validated,
                providers,
                memberships,
                storage,
                jobs,
                &cancel,
                OP,
            )
            .await;
        self.finish_cancel(rev);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn preview_migration_inner(
        &self,
        validated: ValidatedMigrationRequest,
        providers: Vec<Arc<dyn ContentProvider>>,
        memberships: Vec<Membership>,
        storage: &Storage,
        _jobs: &JobManager,
        cancel: &CancellationToken,
        op: &'static str,
    ) -> Result<ProfileMigrationPreviewDto, AppError> {
        let rev = validated.revision;
        let resolved = storage
            .profile_snapshots()
            .scan_profile(validated.profile_id.as_uuid(), cancel.clone())
            .await?;

        let comparison = EnvironmentComparison::validate(
            resolved.profile.game_version.clone(),
            resolved.profile.loader,
            resolved.profile.loader_version.clone(),
            &validated.target_game_version,
            validated.target_loader,
            validated.target_loader_version.as_deref(),
            op,
        )?;

        let paths = storage.paths().clone();
        let pid = validated.profile_id;
        let worlds = tauri::async_runtime::spawn_blocking(move || paths.list_profile_worlds(pid))
            .await
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, op))??;

        let mut notice_codes = vec![
            "saves_preserved_unmodified",
            "config_preserved_unmodified",
            "no_automatic_world_conversion",
            "safety_backup_before_apply",
            "world_compatibility_not_guaranteed",
        ];
        if comparison.cross_loader_transition {
            notice_codes.push("cross_loader_not_guaranteed");
        }
        let world_safety = WorldAndConfigSafetyNotice {
            saves_preserved: true,
            config_preserved: true,
            auto_conversion_performed: false,
            backup_required: true,
            world_compatibility_guaranteed: false,
            world_count: worlds.worlds.len(),
            notice_codes,
        };

        let target_game_version = GameVersion(
            ExternalKey::try_from(comparison.target_game_version.clone())
                .map_err(|_| AppError::invalid_request(op))?,
        );
        let target_loader = profile_loader_to_provider_loader(comparison.target_loader);
        let target_env = Environment {
            game_version: target_game_version,
            loader: target_loader,
            loader_version: comparison.target_loader_version.clone(),
            java_version: validated.java_version.clone(),
            side: validated.side.or(Some(Side::Client)),
        };

        let cache_providers = wrap_providers(&providers);
        let mut projects_to_fetch: BTreeSet<ProjectId> = BTreeSet::new();
        let mut versions_to_fetch: BTreeSet<VersionId> = BTreeSet::new();

        for entry in &resolved.snapshot.entries {
            if !entry.present_on_disk || !entry.enabled {
                continue;
            }
            if let (Some(project), Some(version)) = (&entry.project, &entry.version)
                && policy_permits(&validated.policy, project.0.source())
            {
                projects_to_fetch.insert(project.clone());
                versions_to_fetch.insert(version.clone());
                if validated.policy.allow_source_alternatives {
                    for alt_proj in confirmed_canonical_projects(project, &memberships) {
                        if policy_permits(&validated.policy, alt_proj.0.source()) {
                            projects_to_fetch.insert(alt_proj);
                        }
                    }
                }
            }
        }
        for dec in validated.decisions.values() {
            if let MigrationDecision::ReplaceWith {
                project, version, ..
            } = dec
                && policy_permits(&validated.policy, project.0.source())
            {
                projects_to_fetch.insert(project.clone());
                versions_to_fetch.insert(version.clone());
            }
        }

        let fetched_versions =
            fetch_versions_bounded(&cache_providers, projects_to_fetch, cancel).await?;
        let fetched_details =
            fetch_details_bounded(&cache_providers, versions_to_fetch, cancel).await?;

        let mut items: Vec<MigrationItemAssessment> =
            Vec::with_capacity(resolved.snapshot.entries.len());
        let mut plan_roots: Vec<Selection> = Vec::new();
        let mut removals: Vec<RemovalRequest> = Vec::new();
        let mut disable_entry_keys: BTreeSet<String> = BTreeSet::new();
        let mut warnings: Vec<String> = Vec::new();

        if comparison.cross_loader_transition {
            warnings.push("cross_loader_not_guaranteed".to_owned());
        }
        if worlds.unavailable {
            warnings.push("saves_directory_unavailable".to_owned());
        }

        for entry in &resolved.snapshot.entries {
            let decision = validated
                .decisions
                .get(&entry.key)
                .cloned()
                .unwrap_or(MigrationDecision::Auto);

            let assessment = assess_migration_entry(
                entry,
                &decision,
                &comparison,
                &target_env,
                &validated.policy,
                &resolved,
                &memberships,
                &fetched_versions,
                &fetched_details,
                &cache_providers,
                cancel,
            )
            .await?;

            match assessment.status {
                MigrationItemStatus::Upgrade
                | MigrationItemStatus::Downgrade
                | MigrationItemStatus::Replace
                | MigrationItemStatus::ReplaceWithAlternative => {
                    if let (Some(p), Some(v), Some(f)) = (
                        &assessment.target_project,
                        &assessment.target_version,
                        &assessment.target_file,
                    ) {
                        plan_roots.push(Selection {
                            project: p.clone(),
                            version: v.clone(),
                            file: Some(f.clone()),
                        });
                    }
                }
                MigrationItemStatus::ManualRoute => {
                    if let (Some(p), Some(v), Some(f)) = (
                        &assessment.target_project,
                        &assessment.target_version,
                        &assessment.target_file,
                    ) {
                        plan_roots.push(Selection {
                            project: p.clone(),
                            version: v.clone(),
                            file: Some(f.clone()),
                        });
                    }
                }
                MigrationItemStatus::Disabled => {
                    disable_entry_keys.insert(entry.key.clone());
                    removals.push(RemovalRequest::ByKey(entry.key.clone()));
                }
                MigrationItemStatus::Removed => {
                    removals.push(RemovalRequest::ByKey(entry.key.clone()));
                }
                MigrationItemStatus::Keep
                | MigrationItemStatus::ManualResolution
                | MigrationItemStatus::DisabledPreserved
                | MigrationItemStatus::Missing => {}
            }

            items.push(assessment);
        }

        let mig_target = ProfileMigrationTarget {
            source_game_version: comparison.source_game_version.clone(),
            source_loader: comparison.source_loader,
            source_loader_version: comparison.source_loader_version.clone(),
            target_game_version: comparison.target_game_version.clone(),
            target_loader: comparison.target_loader,
            target_loader_version: comparison.target_loader_version.clone(),
        };

        let (mut plan, mut profile_snapshot, project_kinds) = resolve_reconciliation_with_anchor(
            rev,
            &resolved,
            Some(&target_env),
            &plan_roots,
            &removals,
            &disable_entry_keys,
            &validated.policy,
            &validated.relationship_choices,
            &validated.confirmations,
            validated.java_version.clone(),
            validated.side,
            validated.datapack_world.as_deref(),
            &cache_providers,
            &memberships,
            storage,
            cancel,
            op,
        )
        .await?;

        let mut blocked_reasons = Vec::new();
        if profile_snapshot.stale {
            plan = plan.with_concurrent_change();
            blocked_reasons.push("concurrent_change_detected".to_owned());
        }
        if resolved.profile.state.is_busy() {
            blocked_reasons.push("profile_busy".to_owned());
        } else if resolved.profile.state == ProfileState::NeedsRepair {
            blocked_reasons.push("profile_needs_repair".to_owned());
        }

        // An additional root does not imply a replacement of the chosen installed file.
        let actions_by_key: BTreeMap<_, _> = plan
            .actions()
            .iter()
            .filter_map(|a| Some((a.installed.as_ref()?.key.as_str(), a)))
            .collect();
        let mismatched = items.iter().any(|item| {
            let action = actions_by_key.get(item.entry_key.as_str());
            match item.chosen_decision {
                MigrationDecisionKind::Auto => false,
                MigrationDecisionKind::Keep => {
                    action.is_some_and(|a| !matches!(a.kind, ReconciledActionKind::Keep))
                }
                MigrationDecisionKind::ReplaceWith => {
                    item.target_file.is_none()
                        || action.and_then(|a| a.target.as_ref()?.file.as_ref())
                            != item.target_file.as_ref()
                }
                MigrationDecisionKind::Disable | MigrationDecisionKind::Remove => !action
                    .is_some_and(|a| {
                        matches!(
                            a.kind,
                            ReconciledActionKind::Remove { .. }
                                | ReconciledActionKind::RequiresConfirmation { .. }
                        )
                    }),
            }
        });
        let unresolved_manual = mismatched
            || items.iter().any(|i| {
                matches!(
                    i.status,
                    MigrationItemStatus::ManualResolution | MigrationItemStatus::ManualRoute
                )
            });
        if unresolved_manual {
            blocked_reasons.push("manual_resolution_required".to_owned());
        }

        // Reflect plan-level confirmation requirements back onto items.
        for item in &mut items {
            if let Some(action) = actions_by_key.get(item.entry_key.as_str()) {
                if action.confirmation.is_some() && !action.confirmed {
                    item.confirmation_required = true;
                }
                if matches!(action.kind, ReconciledActionKind::Conflict { .. })
                    && !item
                        .reason_codes
                        .contains(&MigrationReasonCode::DependencyConflict)
                {
                    item.reason_codes
                        .push(MigrationReasonCode::DependencyConflict);
                }
            }
        }

        let summary = summarize_migration(&items, &plan);
        let plan_blocked = !plan_is_executable(&plan);
        if plan_blocked {
            collect_plan_block_reasons(&plan, &mut blocked_reasons);
        }
        if !plan.snapshot_integrity().complete {
            warnings.push("incomplete_snapshot".to_owned());
            blocked_reasons.push("incomplete_snapshot".to_owned());
        }
        blocked_reasons.sort();
        blocked_reasons.dedup();

        let can_apply = !unresolved_manual
            && !plan_blocked
            && blocked_reasons.is_empty()
            && matches!(
                resolved.profile.state,
                ProfileState::Draft | ProfileState::Ready
            );

        let context = InstallPlanContext {
            pins: retained_pins(&plan),
            workspace: None,
            memberships,
            extra_metadata: BTreeMap::new(),
            extra_observations: Vec::new(),
            project_kinds: project_kinds.clone(),
            removals,
            confirmations: validated.confirmations,
            datapack_world: validated.datapack_world.clone(),
            expected_profile_revision: Some(resolved.profile.revision),
            migration: Some(mig_target),
            disable_entry_keys,
        };
        let plan_dto = project_plan(
            &plan,
            &project_kinds,
            validated.datapack_world.as_deref(),
            Some(std::mem::replace(&mut profile_snapshot, resolved.snapshot)),
        );
        if can_apply {
            self.store_cached_plan(validated.profile_id, plan, context);
        }

        Ok(ProfileMigrationPreviewDto {
            revision: rev,
            profile_id: validated.profile_id,
            profile_revision: resolved.profile.revision,
            snapshot_fingerprint: plan_dto.freshness.snapshot_fingerprint.clone(),
            environment_comparison: comparison,
            world_safety,
            items,
            summary,
            warnings,
            can_apply,
            blocked_reasons,
            plan: plan_dto,
        })
    }

    pub(crate) async fn apply_profile_migration(
        &self,
        request: ApplyPlannedActionRequest,
        engine: &InstallEngine,
    ) -> Result<InstallTransactionView, AppError> {
        const OP: &str = "apply_profile_migration";
        let (profile_id, expected_freshness) = validate_apply_request(&request, OP)?;
        let _ = engine.recover_profile(profile_id.as_uuid()).await?;
        let (plan, context) = self.take_verified_cached_plan(
            profile_id,
            request.plan_revision,
            true,
            &expected_freshness,
            OP,
        )?;
        let cancel = self.register_cancel(request.plan_revision);
        let result = engine
            .execute_plan(
                ExecuteInstallRequest {
                    profile_id: profile_id.as_uuid(),
                    plan,
                    context,
                },
                cancel,
            )
            .await;
        self.finish_cancel(request.plan_revision);
        result
    }

    pub(crate) async fn list_profile_backups(
        &self,
        profile_id: Uuid,
        storage: &Storage,
    ) -> Result<Vec<ProfileBackupSummary>, AppError> {
        let profile_id = ProfileId::from_uuid(profile_id)?;
        let _ = storage.profiles().get(profile_id.as_uuid()).await?;
        storage.install().list_profile_backups(profile_id).await
    }
}

// ============================================================================
// Validation helpers
// ============================================================================

struct ValidatedCheckUpdates {
    profile_id: ProfileId,
    entry_keys: Option<BTreeSet<String>>,
    policy: InstallationPolicy,
    ignored_versions: BTreeMap<String, BTreeSet<VersionId>>,
    java_version: Option<String>,
    side: Option<Side>,
}

impl ValidatedCheckUpdates {
    fn validate(input: CheckUpdatesRequest, op: &'static str) -> Result<Self, AppError> {
        let profile_id = ProfileId::from_uuid(input.profile_id)?;
        let entry_keys = match input.entry_keys {
            None => None,
            Some(list) => {
                if list.len() > modhub::updates::MAX_UPDATE_ENTRIES {
                    return Err(AppError::invalid_request(op));
                }
                let mut set = BTreeSet::new();
                for item in list {
                    set.insert(validate_entry_key(&item, op)?);
                }
                Some(set)
            }
        };
        let policy = parse_installation_policy(input.policy, op)?;
        let ignored_versions = parse_ignored_versions(input.ignored_versions, op)?;
        if let Some(ref java) = input.java_version
            && !safe_text(java, 1, 128)
        {
            return Err(AppError::invalid_request(op));
        }
        Ok(Self {
            profile_id,
            entry_keys,
            policy,
            ignored_versions,
            java_version: input.java_version,
            side: input.side.map(Side::from),
        })
    }
}

struct ValidatedPlanUpdates {
    revision: Uuid,
    profile_id: ProfileId,
    scope: UpdateScope,
    policy: InstallationPolicy,
    ignored_versions: BTreeMap<String, BTreeSet<VersionId>>,
    target_overrides: BTreeMap<String, Selection>,
    java_version: Option<String>,
    side: Option<Side>,
    datapack_world: Option<String>,
    relationship_choices: BTreeSet<RelationshipChoice>,
    confirmations: Vec<ActionConfirmation>,
}

impl ValidatedPlanUpdates {
    fn validate(input: PlanUpdatesRequest, op: &'static str) -> Result<Self, AppError> {
        if input.revision.get_version() != Some(uuid::Version::Random) {
            return Err(AppError::invalid_request(op));
        }
        let profile_id = ProfileId::from_uuid(input.profile_id)?;
        let scope = match input.scope {
            UpdateScope::Single { entry_key } => UpdateScope::Single {
                entry_key: validate_entry_key(&entry_key, op)?,
            },
            UpdateScope::Selected { entry_keys } => {
                if entry_keys.is_empty() || entry_keys.len() > modhub::updates::MAX_UPDATE_ENTRIES {
                    return Err(AppError::invalid_request(op));
                }
                let mut out = Vec::with_capacity(entry_keys.len());
                for k in entry_keys {
                    out.push(validate_entry_key(&k, op)?);
                }
                UpdateScope::Selected { entry_keys: out }
            }
            UpdateScope::AllEligible => UpdateScope::AllEligible,
        };
        let policy = parse_installation_policy(input.policy, op)?;
        let ignored_versions = parse_ignored_versions(input.ignored_versions, op)?;
        if input.target_overrides.len() > modhub::updates::MAX_UPDATE_ENTRIES {
            return Err(AppError::invalid_request(op));
        }
        let mut target_overrides = BTreeMap::new();
        for ov in input.target_overrides {
            let key = validate_entry_key(&ov.entry_key, op)?;
            let sel = validate_selection(ov.project, ov.version, ov.file, op)?;
            target_overrides.insert(key, sel);
        }
        if let Some(ref java) = input.java_version
            && !safe_text(java, 1, 128)
        {
            return Err(AppError::invalid_request(op));
        }
        if let Some(ref world) = input.datapack_world
            && !valid_world_name(world)
        {
            return Err(AppError::invalid_request(op));
        }
        if input.relationship_choices.len() > 64 {
            return Err(AppError::invalid_request(op));
        }
        let mut relationship_choices = BTreeSet::new();
        for choice in input.relationship_choices {
            relationship_choices.insert(validate_relationship_choice(choice, op)?);
        }
        let confirmations = parse_confirmations(input.confirmations, op)?;
        Ok(Self {
            revision: input.revision,
            profile_id,
            scope,
            policy,
            ignored_versions,
            target_overrides,
            java_version: input.java_version,
            side: input.side.map(Side::from),
            datapack_world: input.datapack_world,
            relationship_choices,
            confirmations,
        })
    }
}

struct ValidatedMigrationRequest {
    revision: Uuid,
    profile_id: ProfileId,
    target_game_version: String,
    target_loader: ProfileLoader,
    target_loader_version: Option<String>,
    java_version: Option<String>,
    side: Option<Side>,
    datapack_world: Option<String>,
    policy: InstallationPolicy,
    decisions: BTreeMap<String, MigrationDecision>,
    relationship_choices: BTreeSet<RelationshipChoice>,
    confirmations: Vec<ActionConfirmation>,
}

impl ValidatedMigrationRequest {
    fn validate(input: ProfileMigrationRequest, op: &'static str) -> Result<Self, AppError> {
        if input.revision.get_version() != Some(uuid::Version::Random) {
            return Err(AppError::invalid_request(op));
        }
        let profile_id = ProfileId::from_uuid(input.profile_id)?;
        if let Some(ref java) = input.java_version
            && !safe_text(java, 1, 128)
        {
            return Err(AppError::invalid_request(op));
        }
        if let Some(ref world) = input.datapack_world
            && !valid_world_name(world)
        {
            return Err(AppError::invalid_request(op));
        }
        let policy = parse_installation_policy(input.policy, op)?;
        if input.decisions.len() > modhub::updates::MAX_MIGRATION_DECISIONS {
            return Err(AppError::invalid_request(op));
        }
        let mut decisions = BTreeMap::new();
        for item in input.decisions {
            let key = validate_entry_key(&item.entry_key, op)?;
            if let MigrationDecision::ReplaceWith {
                ref project,
                ref version,
                ref file,
            } = item.decision
            {
                let _ = validate_selection(project.clone(), version.clone(), file.clone(), op)?;
            }
            decisions.insert(key, item.decision);
        }
        if input.relationship_choices.len() > 64 {
            return Err(AppError::invalid_request(op));
        }
        let mut relationship_choices = BTreeSet::new();
        for choice in input.relationship_choices {
            relationship_choices.insert(validate_relationship_choice(choice, op)?);
        }
        let confirmations = parse_confirmations(input.confirmations, op)?;
        Ok(Self {
            revision: input.revision,
            profile_id,
            target_game_version: input.target_game_version,
            target_loader: input.target_loader,
            target_loader_version: input.target_loader_version,
            java_version: input.java_version,
            side: input.side.map(Side::from),
            datapack_world: input.datapack_world,
            policy,
            decisions,
            relationship_choices,
            confirmations,
        })
    }
}

fn validate_apply_request(
    request: &ApplyPlannedActionRequest,
    op: &'static str,
) -> Result<(ProfileId, FreshnessSnapshot), AppError> {
    let profile_id = ProfileId::from_uuid(request.profile_id)?;
    if request.plan_revision.get_version() != Some(uuid::Version::Random) {
        return Err(AppError::invalid_request(op));
    }
    let freshness = parse_freshness_snapshot(request.expected_freshness.clone(), op)?;
    Ok((profile_id, freshness))
}

fn validate_selection(
    project: ProjectId,
    version: VersionId,
    file: Option<FileId>,
    op: &'static str,
) -> Result<Selection, AppError> {
    if !valid_source_id(&project.0)
        || !valid_source_id(&version.0)
        || project.0.source() != version.0.source()
    {
        return Err(AppError::invalid_request(op));
    }
    if let Some(ref f) = file
        && (f.version != version || !valid_external_key(&f.external_file))
    {
        return Err(AppError::invalid_request(op));
    }
    Ok(Selection {
        project,
        version,
        file,
    })
}

fn parse_ignored_versions(
    input: Vec<IgnoredVersionEntry>,
    op: &'static str,
) -> Result<BTreeMap<String, BTreeSet<VersionId>>, AppError> {
    if input.len() > modhub::updates::MAX_IGNORED_VERSIONS {
        return Err(AppError::invalid_request(op));
    }
    let mut map: BTreeMap<String, BTreeSet<VersionId>> = BTreeMap::new();
    for item in input {
        let key = validate_entry_key(&item.entry_key, op)?;
        if !valid_source_id(&item.version.0) {
            return Err(AppError::invalid_request(op));
        }
        map.entry(key).or_default().insert(item.version);
    }
    Ok(map)
}

// ============================================================================
// Core Update Discovery & Compatibility Checks
// ============================================================================

fn wrap_providers(
    providers: &[Arc<dyn ContentProvider>],
) -> BTreeMap<Source, Arc<CachingContentProvider>> {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PROVIDER_CALLS));
    let mut map = BTreeMap::new();
    for p in providers {
        map.insert(
            p.source(),
            Arc::new(CachingContentProvider::new(Arc::clone(p), Arc::clone(&sem))),
        );
    }
    map
}

async fn fetch_versions_bounded(
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    projects: BTreeSet<ProjectId>,
    cancel: &CancellationToken,
) -> Result<BTreeMap<ProjectId, Result<Arc<[Version]>, SourceError>>, AppError> {
    let mut join_set = tokio::task::JoinSet::new();
    for project in projects {
        let source = project.0.source();
        let Some(provider) = providers.get(&source).cloned() else {
            continue;
        };
        let tok = cancel.clone();
        join_set.spawn(async move {
            let res = provider.load_all_versions(&project, &tok).await;
            (project, res)
        });
    }
    let mut out = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        let (project, res) =
            joined.map_err(|_| AppError::new(ErrorCode::JobFailed, "fetch_versions"))?;
        if matches!(res, Err(SourceError::Cancelled)) {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "fetch_versions",
            ));
        }
        out.insert(project, res);
    }
    Ok(out)
}

async fn fetch_details_bounded(
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    versions: BTreeSet<VersionId>,
    cancel: &CancellationToken,
) -> Result<BTreeMap<VersionId, Result<Arc<VersionDetails>, SourceError>>, AppError> {
    let mut join_set = tokio::task::JoinSet::new();
    for version in versions {
        let source = version.0.source();
        let Some(provider) = providers.get(&source).cloned() else {
            continue;
        };
        let tok = cancel.clone();
        join_set.spawn(async move {
            let res = provider.load_details_cached(&version, &tok).await;
            (version, res)
        });
    }
    let mut out = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        let (version, res) =
            joined.map_err(|_| AppError::new(ErrorCode::JobFailed, "fetch_details"))?;
        if matches!(res, Err(SourceError::Cancelled)) {
            return Err(AppError::new(ErrorCode::ProviderCancelled, "fetch_details"));
        }
        out.insert(version, res);
    }
    Ok(out)
}

async fn check_updates_internal(
    validated: &ValidatedCheckUpdates,
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    memberships: &[Membership],
    storage: &Storage,
    cancel: &CancellationToken,
    op: &'static str,
) -> Result<(ProfileUpdateCheckReport, ResolvedProfileSnapshot), AppError> {
    let resolved = storage
        .profile_snapshots()
        .scan_profile(validated.profile_id.as_uuid(), cancel.clone())
        .await?;

    let env = Environment {
        game_version: GameVersion(
            ExternalKey::try_from(resolved.profile.game_version.clone())
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?,
        ),
        loader: profile_loader_to_provider_loader(resolved.profile.loader),
        loader_version: resolved.profile.loader_version.clone(),
        java_version: validated.java_version.clone(),
        side: validated.side.or(Some(Side::Client)),
    };

    let mut projects_to_fetch = BTreeSet::new();
    for entry in &resolved.snapshot.entries {
        if let Some(ref filter) = validated.entry_keys
            && !filter.contains(&entry.key)
        {
            continue;
        }
        if let Some(ref project) = entry.project
            && policy_permits(&validated.policy, project.0.source())
        {
            projects_to_fetch.insert(project.clone());
            if validated.policy.allow_source_alternatives {
                for alt in confirmed_canonical_projects(project, memberships) {
                    if policy_permits(&validated.policy, alt.0.source()) {
                        projects_to_fetch.insert(alt);
                    }
                }
            }
        }
    }

    let fetched_versions = fetch_versions_bounded(providers, projects_to_fetch, cancel).await?;
    let mut entries = Vec::new();
    let mut summary = UpdateCheckSummary::default();

    for entry in &resolved.snapshot.entries {
        if let Some(ref filter) = validated.entry_keys
            && !filter.contains(&entry.key)
        {
            continue;
        }
        let item = evaluate_update_entry(
            entry,
            &env,
            &validated.policy,
            validated
                .ignored_versions
                .get(&entry.key)
                .map(|s| s as &BTreeSet<VersionId>),
            &resolved.local_metadata,
            &fetched_versions,
            providers,
            cancel,
        )
        .await?;
        record_update_summary(&mut summary, &item);
        entries.push(item);
    }

    let consistent = storage
        .profile_snapshots()
        .verify_consistency(&resolved.anchor, cancel)
        .await?;
    let stale = resolved.snapshot.stale || !consistent;
    let complete = resolved.snapshot.complete && consistent;

    let mut warnings = Vec::new();
    if stale {
        warnings.push("concurrent_change_detected".to_owned());
    }
    if !complete {
        warnings.push("incomplete_snapshot".to_owned());
    }
    for w in &resolved.snapshot.warnings {
        if matches!(w, SnapshotWarning::LockfileCorrupted { .. }) {
            warnings.push("lockfile_corrupted".to_owned());
        } else if matches!(w, SnapshotWarning::ScanLimitReached { .. }) {
            warnings.push("scan_limit_reached".to_owned());
        }
    }
    warnings.sort();
    warnings.dedup();

    let report = ProfileUpdateCheckReport {
        profile_id: resolved.profile.id,
        profile_revision: resolved.profile.revision,
        snapshot_fingerprint: resolved.snapshot.state_fingerprint.clone(),
        game_version: resolved.profile.game_version.clone(),
        loader: resolved.profile.loader,
        loader_version: resolved.profile.loader_version.clone(),
        stale,
        complete,
        entries,
        summary,
        warnings,
    };
    Ok((report, resolved))
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_update_entry(
    entry: &ProfileInstalledEntry,
    env: &Environment,
    policy: &InstallationPolicy,
    ignored: Option<&BTreeSet<VersionId>>,
    local_metadata: &BTreeMap<Subject, Vec<CompatMetadata>>,
    fetched_versions: &BTreeMap<ProjectId, Result<Arc<[Version]>, SourceError>>,
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    cancel: &CancellationToken,
) -> Result<UpdateCheckEntry, AppError> {
    let title = entry
        .metadata_title
        .clone()
        .unwrap_or_else(|| entry.filename.clone());
    let protection = classify_protection(entry);

    let mut base = UpdateCheckEntry {
        entry_key: entry.key.clone(),
        title,
        filename: entry.filename.clone(),
        content_kind: entry.content_kind.clone(),
        enabled: entry.enabled,
        origin: entry.origin,
        pin: entry.pin,
        locally_modified: entry.locally_modified,
        explicit: entry.explicit,
        current_project: entry.project.clone(),
        current_version: entry.version.clone(),
        current_file: entry.file.clone(),
        current_version_number: entry.version_number.clone(),
        protection,
        status: UpdateItemStatus::UpToDate,
        block_reason: None,
        auto_selectable: false,
        selected_by_default: false,
        candidate: None,
        manual_route: None,
        compatibility_notes: Vec::new(),
    };

    if !entry.enabled {
        base.status = UpdateItemStatus::Disabled;
        base.block_reason = Some(UpdateBlockReason::DisabledFile);
        return Ok(base);
    }
    if entry.origin == InstalledOrigin::Manual && entry.in_lockfile {
        base.status = UpdateItemStatus::ManualFile;
        base.block_reason = Some(UpdateBlockReason::ManualFile);
        return Ok(base);
    }
    if entry.origin == InstalledOrigin::Unknown
        || entry.project.is_none()
        || entry.version.is_none()
    {
        base.status = if !entry.in_lockfile {
            UpdateItemStatus::Untracked
        } else {
            UpdateItemStatus::UnknownOrigin
        };
        base.block_reason = Some(if !entry.in_lockfile {
            UpdateBlockReason::UntrackedFile
        } else {
            UpdateBlockReason::UnknownOrigin
        });
        return Ok(base);
    }

    let project = entry.project.as_ref().expect("checked project");
    let current_ver_id = entry.version.as_ref().expect("checked version");

    if !policy_permits(policy, project.0.source()) {
        base.status = UpdateItemStatus::MetadataUnavailable;
        base.block_reason = Some(UpdateBlockReason::SourceExcluded);
        return Ok(base);
    }

    let Some(versions_res) = fetched_versions.get(project) else {
        base.status = UpdateItemStatus::MetadataUnavailable;
        base.block_reason = Some(UpdateBlockReason::MetadataUnavailable);
        return Ok(base);
    };
    let versions = match versions_res {
        Ok(list) => list,
        Err(_) => {
            base.status = UpdateItemStatus::MetadataUnavailable;
            base.block_reason = Some(UpdateBlockReason::MetadataUnavailable);
            return Ok(base);
        }
    };

    let current_compat = entry.file.as_ref().map(|fid| {
        let subj = Subject::File(fid.clone());
        let recs = local_metadata.get(&subj).cloned().unwrap_or_default();
        assess(subj, env, &recs)
    });
    let current_version_obj = versions.iter().find(|v| &v.id == current_ver_id);

    // Collect compatible upgrade candidates using ONLY semantic/Maven version comparison.
    let mut upgrades: Vec<&Version> = Vec::new();
    let mut saw_indeterminate = false;
    let mut saw_incompatible_newer = false;

    for cand in versions.iter() {
        if &cand.id == current_ver_id {
            continue;
        }
        if ignored.is_some_and(|set| set.contains(&cand.id)) {
            continue;
        }
        if !policy_permits_version(policy, cand) {
            continue;
        }
        let order = compare_versions(
            &env.loader,
            entry.version_number.as_deref(),
            cand.version_number.as_deref(),
        );
        let compat_ok = is_version_compatible(cand, &entry.content_kind, env);
        match order {
            VersionOrder::Upgrade => {
                if compat_ok {
                    upgrades.push(cand);
                } else {
                    saw_incompatible_newer = true;
                }
            }
            VersionOrder::Indeterminate(_) => {
                if compat_ok {
                    saw_indeterminate = true;
                }
            }
            VersionOrder::Same | VersionOrder::Downgrade => {}
        }
    }

    // Rank upgrades from highest version to lowest without relying on publication date.
    sort_upgrade_candidates(&env.loader, policy, &mut upgrades);

    let mut chosen_direct: Option<(&Version, File, VersionOrder)> = None;
    let mut chosen_manual: Option<(&Version, File, UpdateManualRouteView, VersionOrder)> = None;
    let mut detail_unavailable = false;

    if let Some(provider) = providers.get(&project.0.source()) {
        for cand in upgrades {
            match provider.load_details_cached(&cand.id, cancel).await {
                Ok(details) => {
                    if let Some(file) =
                        pick_compatible_direct_file(&details, &entry.content_kind, env)
                    {
                        chosen_direct = Some((cand, file, VersionOrder::Upgrade));
                        break;
                    } else if chosen_manual.is_none()
                        && let Some((file, route)) =
                            pick_compatible_manual_file(&details, &entry.content_kind, env)
                    {
                        chosen_manual = Some((cand, file, route, VersionOrder::Upgrade));
                    } else {
                        saw_incompatible_newer = true;
                    }
                }
                Err(SourceError::Cancelled) => {
                    return Err(AppError::new(
                        ErrorCode::ProviderCancelled,
                        "check_profile_updates",
                    ));
                }
                Err(_) => {
                    detail_unavailable = true;
                }
            }
        }
    }

    if let Some((cand, file, order)) = chosen_direct {
        base.candidate = Some(VersionDiffView {
            installed_version: entry.version_number.clone(),
            installed_filename: entry.filename.clone(),
            candidate_version: cand.version_number.clone(),
            candidate_filename: file.filename.clone(),
            candidate_project: cand.project.clone(),
            candidate_version_id: cand.id.clone(),
            candidate_file_id: file.id.clone(),
            version_order: version_order_str(&order).to_owned(),
            channel: cand.channel.clone(),
            source: cand.project.0.source(),
            size_bytes: file.size_bytes,
            official_url: file.provenance.official_url.clone(),
        });
    } else if let Some((cand, file, route, order)) = chosen_manual {
        base.candidate = Some(VersionDiffView {
            installed_version: entry.version_number.clone(),
            installed_filename: entry.filename.clone(),
            candidate_version: cand.version_number.clone(),
            candidate_filename: file.filename.clone(),
            candidate_project: cand.project.clone(),
            candidate_version_id: cand.id.clone(),
            candidate_file_id: file.id.clone(),
            version_order: version_order_str(&order).to_owned(),
            channel: cand.channel.clone(),
            source: cand.project.0.source(),
            size_bytes: file.size_bytes,
            official_url: Some(route.official_url.clone()),
        });
        base.manual_route = Some(route);
    }

    match protection {
        UpdateProtection::PinnedVersion => {
            base.status = UpdateItemStatus::Pinned;
            base.block_reason = Some(UpdateBlockReason::PinnedVersion);
            return Ok(base);
        }
        UpdateProtection::PinnedFile => {
            base.status = UpdateItemStatus::Pinned;
            base.block_reason = Some(UpdateBlockReason::PinnedFile);
            return Ok(base);
        }
        UpdateProtection::ManualFile => {
            base.status = UpdateItemStatus::ManualFile;
            base.block_reason = Some(UpdateBlockReason::ManualFile);
            return Ok(base);
        }
        UpdateProtection::LocallyModified => {
            base.status = UpdateItemStatus::LocallyModified;
            base.block_reason = Some(UpdateBlockReason::LocallyModified);
            return Ok(base);
        }
        UpdateProtection::Untracked => {
            base.status = UpdateItemStatus::Untracked;
            base.block_reason = Some(UpdateBlockReason::UntrackedFile);
            return Ok(base);
        }
        UpdateProtection::UnknownOrigin => {
            base.status = UpdateItemStatus::UnknownOrigin;
            base.block_reason = Some(UpdateBlockReason::UnknownOrigin);
            return Ok(base);
        }
        UpdateProtection::Disabled => {
            base.status = UpdateItemStatus::Disabled;
            base.block_reason = Some(UpdateBlockReason::DisabledFile);
            return Ok(base);
        }
        UpdateProtection::None => {}
    }

    if base.manual_route.is_some() {
        base.status = UpdateItemStatus::ManualRoute;
        base.block_reason = Some(UpdateBlockReason::ManualDownloadRequired);
        return Ok(base);
    }
    if base.candidate.is_some() {
        base.status = UpdateItemStatus::UpdateAvailable;
        base.auto_selectable = true;
        base.selected_by_default = true;
        return Ok(base);
    }
    if saw_indeterminate {
        base.status = UpdateItemStatus::Indeterminate;
        base.block_reason = Some(UpdateBlockReason::IndeterminateVersionOrder);
        base.compatibility_notes
            .push("indeterminate_version_order".to_owned());
        return Ok(base);
    }
    if detail_unavailable || current_version_obj.is_none() {
        base.status = UpdateItemStatus::MetadataUnavailable;
        base.block_reason = Some(UpdateBlockReason::MetadataUnavailable);
        return Ok(base);
    }

    let current_incompatible = current_version_obj
        .is_some_and(|v| !is_version_compatible(v, &entry.content_kind, env))
        || current_compat
            .as_ref()
            .is_some_and(|a| a.state == CompatState::Incompatible);

    if current_incompatible {
        base.status = UpdateItemStatus::Incompatible;
        base.block_reason = Some(UpdateBlockReason::NoCompatibleVersion);
    } else {
        base.status = UpdateItemStatus::UpToDate;
        if saw_incompatible_newer {
            base.compatibility_notes
                .push("newer_versions_incompatible_with_environment".to_owned());
        }
    }

    Ok(base)
}

fn classify_protection(entry: &ProfileInstalledEntry) -> UpdateProtection {
    if !entry.enabled {
        UpdateProtection::Disabled
    } else if entry.origin == InstalledOrigin::Unknown || entry.project.is_none() {
        if !entry.in_lockfile {
            UpdateProtection::Untracked
        } else {
            UpdateProtection::UnknownOrigin
        }
    } else if !entry.in_lockfile {
        UpdateProtection::Untracked
    } else if entry.locally_modified {
        UpdateProtection::LocallyModified
    } else if entry.origin == InstalledOrigin::Manual {
        UpdateProtection::ManualFile
    } else if entry.pin == PinMode::File {
        UpdateProtection::PinnedFile
    } else if entry.pin == PinMode::Version {
        UpdateProtection::PinnedVersion
    } else {
        UpdateProtection::None
    }
}

fn record_update_summary(summary: &mut UpdateCheckSummary, item: &UpdateCheckEntry) {
    summary.total_entries += 1;
    match item.status {
        UpdateItemStatus::UpdateAvailable => summary.available_count += 1,
        UpdateItemStatus::UpToDate => summary.up_to_date_count += 1,
        UpdateItemStatus::Pinned => {
            summary.pinned_count += 1;
            summary.protected_count += 1;
        }
        UpdateItemStatus::ManualFile
        | UpdateItemStatus::LocallyModified
        | UpdateItemStatus::Untracked => summary.protected_count += 1,
        UpdateItemStatus::Incompatible => summary.incompatible_count += 1,
        UpdateItemStatus::ManualRoute => summary.manual_route_count += 1,
        UpdateItemStatus::Indeterminate => summary.indeterminate_count += 1,
        UpdateItemStatus::MetadataUnavailable => summary.unavailable_count += 1,
        UpdateItemStatus::UnknownOrigin => summary.unknown_count += 1,
        UpdateItemStatus::Disabled => summary.disabled_count += 1,
    }
}

// ============================================================================
// Core Migration Assessment
// ============================================================================

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn assess_migration_entry(
    entry: &ProfileInstalledEntry,
    decision: &MigrationDecision,
    comparison: &EnvironmentComparison,
    target_env: &Environment,
    policy: &InstallationPolicy,
    resolved: &ResolvedProfileSnapshot,
    memberships: &[Membership],
    fetched_versions: &BTreeMap<ProjectId, Result<Arc<[Version]>, SourceError>>,
    fetched_details: &BTreeMap<VersionId, Result<Arc<VersionDetails>, SourceError>>,
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    cancel: &CancellationToken,
) -> Result<MigrationItemAssessment, AppError> {
    let title = entry
        .metadata_title
        .clone()
        .unwrap_or_else(|| entry.filename.clone());
    let is_protected = entry.pin != PinMode::None
        || entry.origin == InstalledOrigin::Manual
        || entry.locally_modified
        || !entry.in_lockfile;

    let mut available_decisions = vec![MigrationDecisionKind::Auto, MigrationDecisionKind::Keep];
    if entry.enabled && entry.content_kind == ContentKind::Mod && entry.present_on_disk {
        available_decisions.push(MigrationDecisionKind::Disable);
    }
    if entry.present_on_disk {
        available_decisions.push(MigrationDecisionKind::Remove);
        available_decisions.push(MigrationDecisionKind::ReplaceWith);
    }

    let chosen_decision = match decision {
        MigrationDecision::Auto => MigrationDecisionKind::Auto,
        MigrationDecision::Keep => MigrationDecisionKind::Keep,
        MigrationDecision::ReplaceWith { .. } => MigrationDecisionKind::ReplaceWith,
        MigrationDecision::Disable => MigrationDecisionKind::Disable,
        MigrationDecision::Remove => MigrationDecisionKind::Remove,
    };

    let mut out = MigrationItemAssessment {
        entry_key: entry.key.clone(),
        title,
        filename: entry.filename.clone(),
        content_kind: entry.content_kind.clone(),
        origin: entry.origin,
        pin: entry.pin,
        locally_modified: entry.locally_modified,
        status: MigrationItemStatus::ManualResolution,
        reason_codes: Vec::new(),
        current_version_number: entry.version_number.clone(),
        target_project: entry.project.clone(),
        target_version: entry.version.clone(),
        target_file: entry.file.clone(),
        target_version_number: entry.version_number.clone(),
        target_filename: Some(entry.filename.clone()),
        target_source: entry.project.as_ref().map(|p| p.0.source()),
        available_decisions,
        chosen_decision,
        manual_route: None,
        confirmation_required: false,
    };

    if !entry.present_on_disk {
        out.status = MigrationItemStatus::Missing;
        out.reason_codes.push(MigrationReasonCode::MissingFromDisk);
        return Ok(out);
    }
    if !entry.enabled {
        out.available_decisions
            .retain(|d| !matches!(d, MigrationDecisionKind::ReplaceWith));
        if matches!(decision, MigrationDecision::Remove) {
            out.status = MigrationItemStatus::Removed;
            out.reason_codes.push(MigrationReasonCode::RemovedByUser);
            out.confirmation_required = is_protected;
            return Ok(out);
        }
        out.status = MigrationItemStatus::DisabledPreserved;
        out.reason_codes
            .push(MigrationReasonCode::DisabledPreserved);
        return Ok(out);
    }

    if comparison.target_loader == ProfileLoader::Vanilla && entry.content_kind == ContentKind::Mod
    {
        out.available_decisions.retain(|d| {
            matches!(
                d,
                MigrationDecisionKind::Disable | MigrationDecisionKind::Remove
            )
        });
        if !matches!(
            decision,
            MigrationDecision::Disable | MigrationDecision::Remove
        ) {
            out.status = MigrationItemStatus::ManualResolution;
            out.reason_codes
                .push(MigrationReasonCode::VanillaTargetDisallowsModLoader);
            return Ok(out);
        }
    }

    // Explicit user actions: Disable / Remove / ReplaceWith / Keep
    match decision {
        MigrationDecision::Disable => {
            if entry.content_kind != ContentKind::Mod {
                return Err(AppError::invalid_request("preview_profile_migration"));
            }
            out.status = MigrationItemStatus::Disabled;
            out.reason_codes.push(MigrationReasonCode::DisabledByUser);
            if is_protected {
                out.reason_codes
                    .push(MigrationReasonCode::ProtectedFileRequiresConfirmation);
                out.confirmation_required = true;
            }
            return Ok(out);
        }
        MigrationDecision::Remove => {
            out.status = MigrationItemStatus::Removed;
            out.reason_codes.push(MigrationReasonCode::RemovedByUser);
            if is_protected {
                out.reason_codes
                    .push(MigrationReasonCode::ProtectedFileRequiresConfirmation);
                out.confirmation_required = true;
            }
            return Ok(out);
        }
        MigrationDecision::ReplaceWith {
            project,
            version,
            file,
        } => {
            let provider = providers.get(&project.0.source()).ok_or_else(|| {
                AppError::new(ErrorCode::ProviderDisabled, "preview_profile_migration")
            })?;
            let details = provider
                .load_details_cached(version, cancel)
                .await
                .map_err(AppError::from)?;
            if details.version.project != *project
                || details.version.id != *version
                || !is_version_compatible(&details.version, &entry.content_kind, target_env)
            {
                out.status = MigrationItemStatus::ManualResolution;
                out.reason_codes
                    .push(MigrationReasonCode::NoCompatibleVersionForTarget);
                return Ok(out);
            }
            let selected_file = if let Some(fid) = file {
                details.files.iter().find(|f| &f.id == fid).cloned()
            } else {
                pick_compatible_direct_file(&details, &entry.content_kind, target_env)
            };
            let Some(target_file) = selected_file else {
                out.status = MigrationItemStatus::ManualResolution;
                out.reason_codes
                    .push(MigrationReasonCode::NoCompatibleVersionForTarget);
                return Ok(out);
            };
            let order = compare_versions(
                &target_env.loader,
                entry.version_number.as_deref(),
                details.version.version_number.as_deref(),
            );
            let source_switched = entry
                .project
                .as_ref()
                .is_some_and(|p| p.0.source() != project.0.source());
            out.target_project = Some(project.clone());
            out.target_version = Some(version.clone());
            out.target_file = Some(target_file.id.clone());
            out.target_version_number = details.version.version_number.clone();
            out.target_filename = Some(target_file.filename.clone());
            out.target_source = Some(project.0.source());
            if let Some(route) = manual_route_view(&target_file) {
                out.status = MigrationItemStatus::ManualRoute;
                out.manual_route = Some(route);
                out.reason_codes
                    .push(MigrationReasonCode::ManualDownloadRequired);
                return Ok(out);
            }
            let verified_alternative = source_switched
                && entry.project.as_ref().is_some_and(|p| {
                    confirmed_canonical_projects(p, memberships).contains(project)
                });
            out.status = if verified_alternative {
                MigrationItemStatus::ReplaceWithAlternative
            } else {
                match order {
                    VersionOrder::Upgrade => MigrationItemStatus::Upgrade,
                    VersionOrder::Downgrade => MigrationItemStatus::Downgrade,
                    _ => MigrationItemStatus::Replace,
                }
            };
            if is_protected {
                out.confirmation_required = true;
                out.reason_codes
                    .push(MigrationReasonCode::ProtectedFileRequiresConfirmation);
            }
            return Ok(out);
        }
        MigrationDecision::Keep | MigrationDecision::Auto => {}
    }

    // Unknown or untracked local file without provider selection
    let Some(project) = &entry.project else {
        let local_ok = entry.content_kind != ContentKind::Mod
            || entry.file.as_ref().is_some_and(|fid| {
                let subj = Subject::File(fid.clone());
                let recs = resolved
                    .local_metadata
                    .get(&subj)
                    .cloned()
                    .unwrap_or_default();
                assess(subj, target_env, &recs).state == CompatState::CompatibleMetadata
            });
        if (local_ok && comparison.target_loader != ProfileLoader::Vanilla)
            || entry.content_kind != ContentKind::Mod
        {
            out.status = MigrationItemStatus::Keep;
            out.reason_codes
                .push(MigrationReasonCode::UnknownOriginNeedsReview);
        } else {
            out.status = MigrationItemStatus::ManualResolution;
            out.reason_codes
                .push(MigrationReasonCode::UnknownOriginNeedsReview);
            if comparison.target_loader == ProfileLoader::Vanilla {
                out.reason_codes
                    .push(MigrationReasonCode::VanillaTargetDisallowsModLoader);
            } else if comparison.cross_loader_transition {
                out.reason_codes
                    .push(MigrationReasonCode::CrossLoaderNotGuaranteed);
            }
        }
        return Ok(out);
    };

    let current_ver_id = entry.version.as_ref();
    let current_details = current_ver_id.and_then(|vid| {
        fetched_details
            .get(vid)
            .and_then(|res| res.as_ref().ok())
            .cloned()
    });
    let current_compatible = current_details.as_ref().is_some_and(|details| {
        is_version_compatible(&details.version, &entry.content_kind, target_env)
            && entry.file.as_ref().is_some_and(|fid| {
                details
                    .files
                    .iter()
                    .find(|f| &f.id == fid)
                    .is_some_and(|f| {
                        is_file_compatible(
                            f,
                            &details.dependencies,
                            &entry.content_kind,
                            target_env,
                        )
                    })
            })
    });

    if matches!(decision, MigrationDecision::Keep) && !current_compatible {
        out.status = MigrationItemStatus::ManualResolution;
        out.reason_codes.push(if current_details.is_some() {
            MigrationReasonCode::NoCompatibleVersionForTarget
        } else {
            MigrationReasonCode::MetadataUnavailable
        });
        return Ok(out);
    }
    if current_compatible
        && (!policy.replace_compatible_installed || matches!(decision, MigrationDecision::Keep))
    {
        out.status = MigrationItemStatus::Keep;
        out.reason_codes
            .push(MigrationReasonCode::AlreadyCompatible);
        return Ok(out);
    }

    // Search compatible versions on primary project (and verified canonical alternatives if allowed).
    let mut best_upgrade: Option<(&Version, File)> = None;
    let mut best_replace: Option<(&Version, File)> = None;
    let mut best_downgrade: Option<(&Version, File)> = None;
    let mut best_manual: Option<(&Version, File, UpdateManualRouteView)> = None;
    let mut saw_indeterminate = false;
    let mut metadata_unavailable = false;

    if !policy_permits(policy, project.0.source()) {
        metadata_unavailable = true;
    } else if let Some(versions_res) = fetched_versions.get(project) {
        match versions_res {
            Ok(versions) => {
                let mut compat_cands: Vec<&Version> = versions
                    .iter()
                    .filter(|v| {
                        policy_permits_version(policy, v)
                            && is_version_compatible(v, &entry.content_kind, target_env)
                    })
                    .collect();
                sort_upgrade_candidates(&target_env.loader, policy, &mut compat_cands);

                if let Some(provider) = providers.get(&project.0.source()) {
                    for cand in compat_cands {
                        match provider.load_details_cached(&cand.id, cancel).await {
                            Ok(details) => {
                                let direct = pick_compatible_direct_file(
                                    &details,
                                    &entry.content_kind,
                                    target_env,
                                );
                                let manual = if direct.is_none() {
                                    pick_compatible_manual_file(
                                        &details,
                                        &entry.content_kind,
                                        target_env,
                                    )
                                } else {
                                    None
                                };
                                let order = compare_versions(
                                    &target_env.loader,
                                    entry.version_number.as_deref(),
                                    cand.version_number.as_deref(),
                                );
                                if let Some(file) = direct {
                                    match order {
                                        VersionOrder::Upgrade => {
                                            best_upgrade.get_or_insert((cand, file));
                                        }
                                        VersionOrder::Same => {
                                            best_replace.get_or_insert((cand, file));
                                        }
                                        VersionOrder::Downgrade => {
                                            best_downgrade.get_or_insert((cand, file));
                                        }
                                        VersionOrder::Indeterminate(_) => {
                                            saw_indeterminate = true;
                                        }
                                    }
                                } else if let Some((file, route)) = manual {
                                    best_manual.get_or_insert((cand, file, route));
                                }
                            }
                            Err(SourceError::Cancelled) => {
                                return Err(AppError::new(
                                    ErrorCode::ProviderCancelled,
                                    "preview_profile_migration",
                                ));
                            }
                            Err(_) => {
                                metadata_unavailable = true;
                            }
                        }
                    }
                }
            }
            Err(_) => {
                metadata_unavailable = true;
            }
        }
    } else {
        metadata_unavailable = true;
    }

    if let Some((cand, file)) = best_upgrade {
        apply_target_selection(
            &mut out,
            cand,
            file,
            MigrationItemStatus::Upgrade,
            is_protected,
        );
        out.reason_codes
            .push(MigrationReasonCode::TargetUpgradeAvailable);
        return Ok(out);
    }
    if let Some((cand, file)) = best_replace {
        apply_target_selection(
            &mut out,
            cand,
            file,
            MigrationItemStatus::Replace,
            is_protected,
        );
        out.reason_codes
            .push(MigrationReasonCode::TargetVersionReplacement);
        return Ok(out);
    }
    if let Some((cand, file)) = best_downgrade {
        apply_target_selection(
            &mut out,
            cand,
            file,
            MigrationItemStatus::Downgrade,
            is_protected,
        );
        out.reason_codes
            .push(MigrationReasonCode::TargetDowngradeRequired);
        return Ok(out);
    }

    // Check verified canonical alternatives ONLY via Matching Engine memberships (never by title!).
    if policy.allow_source_alternatives {
        for alt_project in confirmed_canonical_projects(project, memberships) {
            if !policy_permits(policy, alt_project.0.source()) {
                continue;
            }
            if let Some(Ok(versions)) = fetched_versions.get(&alt_project) {
                let mut compat_cands: Vec<&Version> = versions
                    .iter()
                    .filter(|v| {
                        policy_permits_version(policy, v)
                            && is_version_compatible(v, &entry.content_kind, target_env)
                    })
                    .collect();
                sort_upgrade_candidates(&target_env.loader, policy, &mut compat_cands);
                if let Some(provider) = providers.get(&alt_project.0.source()) {
                    for cand in compat_cands {
                        if let Ok(details) = provider.load_details_cached(&cand.id, cancel).await
                            && let Some(file) = pick_compatible_direct_file(
                                &details,
                                &entry.content_kind,
                                target_env,
                            )
                        {
                            apply_target_selection(
                                &mut out,
                                cand,
                                file,
                                MigrationItemStatus::ReplaceWithAlternative,
                                true,
                            );
                            out.reason_codes
                                .push(MigrationReasonCode::VerifiedCrossSourceAlternative);
                            return Ok(out);
                        }
                    }
                }
            }
        }
    }

    if let Some((cand, file, route)) = best_manual {
        out.target_project = Some(cand.project.clone());
        out.target_version = Some(cand.id.clone());
        out.target_file = Some(file.id.clone());
        out.target_version_number = cand.version_number.clone();
        out.target_filename = Some(file.filename.clone());
        out.target_source = Some(cand.project.0.source());
        out.manual_route = Some(route);
        out.status = MigrationItemStatus::ManualRoute;
        out.reason_codes
            .push(MigrationReasonCode::ManualDownloadRequired);
        return Ok(out);
    }

    out.status = MigrationItemStatus::ManualResolution;
    if saw_indeterminate {
        out.reason_codes
            .push(MigrationReasonCode::IndeterminateVersionOrder);
    }
    if metadata_unavailable {
        out.reason_codes
            .push(MigrationReasonCode::MetadataUnavailable);
    }
    if comparison.cross_loader_transition {
        out.reason_codes
            .push(MigrationReasonCode::CrossLoaderNotGuaranteed);
    }
    out.reason_codes
        .push(MigrationReasonCode::NoCompatibleVersionForTarget);
    Ok(out)
}

fn apply_target_selection(
    out: &mut MigrationItemAssessment,
    cand: &Version,
    file: File,
    status: MigrationItemStatus,
    confirmation_required: bool,
) {
    out.status = status;
    out.target_project = Some(cand.project.clone());
    out.target_version = Some(cand.id.clone());
    out.target_file = Some(file.id.clone());
    out.target_version_number = cand.version_number.clone();
    out.target_filename = Some(file.filename.clone());
    out.target_source = Some(cand.project.0.source());
    if confirmation_required {
        out.confirmation_required = true;
        out.reason_codes
            .push(MigrationReasonCode::ProtectedFileRequiresConfirmation);
    }
}

// ============================================================================
// Shared Resolver Invocation & Compatibility Helpers
// ============================================================================

#[allow(clippy::too_many_arguments)]
async fn resolve_reconciliation_with_anchor(
    revision: Uuid,
    resolved: &ResolvedProfileSnapshot,
    override_env: Option<&Environment>,
    roots: &[Selection],
    removals: &[RemovalRequest],
    disable_entry_keys: &BTreeSet<String>,
    policy: &InstallationPolicy,
    relationship_choices: &BTreeSet<RelationshipChoice>,
    confirmations: &[ActionConfirmation],
    java_version: Option<String>,
    side: Option<Side>,
    datapack_world: Option<&str>,
    providers: &BTreeMap<Source, Arc<CachingContentProvider>>,
    memberships: &[Membership],
    storage: &Storage,
    cancel: &CancellationToken,
    op: &'static str,
) -> Result<
    (
        InstallPlan,
        ProfileInstalledSnapshot,
        BTreeMap<ProjectId, ContentKind>,
    ),
    AppError,
> {
    let (game_version, loader, loader_version) = if let Some(env) = override_env {
        (
            env.game_version.clone(),
            env.loader.clone(),
            env.loader_version.clone(),
        )
    } else {
        (
            GameVersion(
                ExternalKey::try_from(resolved.profile.game_version.clone())
                    .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?,
            ),
            profile_loader_to_provider_loader(resolved.profile.loader),
            resolved.profile.loader_version.clone(),
        )
    };

    let installed = resolved.snapshot.to_resolver_snapshot();
    let mut project_kinds = resolved.project_kinds.clone();
    let mut metadata = BTreeMap::new();
    for sel in roots {
        if !project_kinds.contains_key(&sel.project)
            && let Some(provider) = providers.get(&sel.project.0.source())
            && let Ok(project) = provider.project(sel.project.clone(), cancel.clone()).await
            && let Some(kind) = project
                .kinds
                .as_deref()
                .and_then(|kinds| kinds.first())
                .cloned()
        {
            project_kinds.insert(sel.project.clone(), kind.clone());
            metadata
                .entry(Subject::Project(sel.project.clone()))
                .or_insert_with(|| {
                    vec![CompatMetadata {
                        kind: Some(kind),
                        ..Default::default()
                    }]
                });
        }
    }
    for (subject, records) in &resolved.local_metadata {
        metadata
            .entry(subject.clone())
            .or_insert_with(Vec::new)
            .extend(records.iter().cloned());
    }

    let snapshot_integrity = SnapshotIntegrity {
        complete: resolved.snapshot.complete,
        stale: resolved.snapshot.stale,
    };
    let state_digest =
        build_context_state_digest(Some(&resolved.snapshot.state_fingerprint), datapack_world);
    let state_digest =
        crate::install_engine::bind_disabled_entries(state_digest, disable_entry_keys)?;

    let provider_refs: Vec<&dyn ContentProvider> = providers
        .values()
        .map(|p| p.as_ref() as &dyn ContentProvider)
        .collect();
    let resolver =
        Resolver::new(provider_refs, ResolveLimits::default()).map_err(AppError::from)?;
    let resolve_request = ResolveRequest {
        revision,
        roots,
        game_version,
        loader,
        memberships,
        observations: &resolved.local_observations,
    };
    let inputs = Inputs {
        loader_version,
        java_version,
        side,
        installed: &[],
        metadata,
    };
    let reconciliation = ReconciliationRequest {
        policy,
        relationship_choices,
        snapshot: &installed,
        removals,
        confirmations,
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

    let mut profile_snapshot = resolved.snapshot.clone();
    if !profile_snapshot.stale {
        let consistent = storage
            .profile_snapshots()
            .verify_consistency(&resolved.anchor, cancel)
            .await?;
        if !consistent {
            profile_snapshot.stale = true;
            profile_snapshot.complete = false;
            if !profile_snapshot
                .warnings
                .contains(&SnapshotWarning::ConcurrentChangeDetected)
            {
                profile_snapshot
                    .warnings
                    .push(SnapshotWarning::ConcurrentChangeDetected);
            }
            plan = plan.with_concurrent_change();
        }
    }

    for action in plan.actions() {
        if let Some(target) = &action.target
            && !project_kinds.contains_key(&target.project)
            && let Some(provider) = providers.get(&target.project.0.source())
            && let Ok(project) = provider
                .project(target.project.clone(), cancel.clone())
                .await
            && let Some(kind) = project
                .kinds
                .as_deref()
                .and_then(|kinds| kinds.first())
                .cloned()
        {
            project_kinds.insert(target.project.clone(), kind);
        }
    }

    Ok((plan, profile_snapshot, project_kinds))
}

fn confirmed_canonical_projects(project: &ProjectId, memberships: &[Membership]) -> Vec<ProjectId> {
    let mut out = Vec::new();
    let mut ids: BTreeSet<CanonicalProjectId> = BTreeSet::new();
    for m in memberships {
        if let Some(cid) = m.canonical_for(project) {
            ids.insert(cid);
        }
    }
    if ids.len() != 1 {
        return out;
    }
    let cid = ids.into_iter().next().unwrap();
    for m in memberships {
        for p in m.projects() {
            if p != project && m.canonical_for(p) == Some(cid) && !out.contains(p) {
                out.push(p.clone());
            }
        }
    }
    out
}

fn policy_permits(policy: &InstallationPolicy, source: Source) -> bool {
    policy
        .allowed_sources
        .as_ref()
        .is_none_or(|allowed| allowed.contains(&source))
}

fn policy_permits_version(policy: &InstallationPolicy, version: &Version) -> bool {
    if !policy_permits(policy, version.project.0.source()) {
        return false;
    }
    let rank = match version.channel.as_ref() {
        Some(ReleaseChannel::Release) => Some(0),
        Some(ReleaseChannel::Beta)
            if policy.channels
                != modhub::dependencies::resolver::preview::ChannelPolicy::ReleaseOnly =>
        {
            Some(1)
        }
        Some(ReleaseChannel::Alpha)
            if policy.channels
                == modhub::dependencies::resolver::preview::ChannelPolicy::IncludeAlpha =>
        {
            Some(2)
        }
        _ => None,
    };
    rank.is_some()
}

fn is_version_compatible(version: &Version, kind: &ContentKind, env: &Environment) -> bool {
    let subject = Subject::Version(version.id.clone());
    let record = CompatMetadata {
        kind: Some(kind.clone()),
        game_versions: version.game_versions.clone(),
        loaders: version.loaders.clone(),
        ..Default::default()
    };
    let report = assess(subject, env, &[record]);
    if matches!(
        report.state,
        CompatState::Incompatible | CompatState::PotentialConflict
    ) {
        return false;
    }
    let game_ok = version
        .game_versions
        .as_ref()
        .is_some_and(|list| list.contains(&env.game_version));
    let uses_loader = matches!(
        kind,
        ContentKind::Mod | ContentKind::Modpack | ContentKind::Other(_)
    );
    let loader_ok = if uses_loader {
        version
            .loaders
            .as_ref()
            .is_some_and(|list| list.contains(&env.loader))
    } else {
        version
            .loaders
            .as_ref()
            .is_none_or(|list| list.is_empty() || list.contains(&env.loader))
    };
    game_ok && loader_ok
}

fn is_file_compatible(
    file: &File,
    dependencies: &[Dependency],
    kind: &ContentKind,
    env: &Environment,
) -> bool {
    let _ = dependencies;
    let subject = Subject::File(file.id.clone());
    let record = CompatMetadata {
        kind: Some(kind.clone()),
        game_versions: Some(vec![env.game_version.clone()]),
        loaders: Some(vec![env.loader.clone()]),
        ..Default::default()
    };
    let report = assess(subject, env, &[record]);
    report.state != CompatState::Incompatible
}

fn pick_compatible_direct_file(
    details: &VersionDetails,
    kind: &ContentKind,
    env: &Environment,
) -> Option<File> {
    let direct: Vec<&File> = details
        .files
        .iter()
        .filter(|f| {
            matches!(f.download, DownloadAccess::Direct { .. })
                && is_file_compatible(f, &details.dependencies, kind, env)
        })
        .collect();
    if direct.len() == 1 {
        return Some(direct[0].clone());
    }
    direct
        .into_iter()
        .find(|f| f.primary == Some(true))
        .cloned()
}

fn pick_compatible_manual_file(
    details: &VersionDetails,
    kind: &ContentKind,
    env: &Environment,
) -> Option<(File, UpdateManualRouteView)> {
    let manual: Vec<&File> = details
        .files
        .iter()
        .filter(|f| {
            matches!(f.download, DownloadAccess::Manual { .. })
                && is_file_compatible(f, &details.dependencies, kind, env)
        })
        .collect();
    let chosen = if manual.len() == 1 {
        manual[0]
    } else {
        manual.into_iter().find(|f| f.primary == Some(true))?
    };
    let route = manual_route_view(chosen)?;
    Some((chosen.clone(), route))
}

fn manual_route_view(file: &File) -> Option<UpdateManualRouteView> {
    let DownloadAccess::Manual { ref official_url } = file.download else {
        return None;
    };
    if file.id.version.0.source() != Source::Curseforge
        || official_url.len() > 2_048
        || official_url.contains('\\')
        || official_url.chars().any(char::is_control)
    {
        return None;
    }
    let canonical = modhub::providers::curseforge::site_url(official_url)?;
    Some(UpdateManualRouteView {
        file: file.id.clone(),
        official_url: canonical,
        reason: manual_reason_label(
            modhub::dependencies::resolver::preview::ManualReason::DistributionRestricted,
        ),
    })
}

fn sort_upgrade_candidates<'a>(
    loader: &Loader,
    policy: &InstallationPolicy,
    candidates: &mut Vec<&'a Version>,
) {
    // Insertion sort using partial semantic/Maven ordering so non-comparable pairs never panic `sort_by`.
    let mut ordered: Vec<&'a Version> = Vec::with_capacity(candidates.len());
    for cand in candidates.drain(..) {
        let mut insert_at = ordered.len();
        for (idx, existing) in ordered.iter().enumerate() {
            let cmp = compare_versions(
                loader,
                existing.version_number.as_deref(),
                cand.version_number.as_deref(),
            );
            let better = match cmp {
                VersionOrder::Upgrade => true,
                VersionOrder::Downgrade => false,
                VersionOrder::Same | VersionOrder::Indeterminate(_) => {
                    channel_rank(policy, cand.channel.as_ref())
                        < channel_rank(policy, existing.channel.as_ref())
                }
            };
            if better {
                insert_at = idx;
                break;
            }
        }
        ordered.insert(insert_at, cand);
    }
    *candidates = ordered;
}

fn channel_rank(_policy: &InstallationPolicy, channel: Option<&ReleaseChannel>) -> u8 {
    match channel {
        Some(ReleaseChannel::Release) => 0,
        Some(ReleaseChannel::Beta) => 1,
        Some(ReleaseChannel::Alpha) => 2,
        Some(ReleaseChannel::Other(_)) | None => 3,
    }
}

fn version_order_str(order: &VersionOrder) -> &'static str {
    match order {
        VersionOrder::Upgrade => "upgrade",
        VersionOrder::Downgrade => "downgrade",
        VersionOrder::Same => "same",
        VersionOrder::Indeterminate(_) => "indeterminate",
    }
}

fn policy_permits_source_check(plan: &InstallPlan) -> bool {
    plan.status() != PlanStatus::Blocked
        && plan.graph().is_complete()
        && plan.snapshot_integrity().complete
        && !plan.snapshot_integrity().stale
        && plan.confirmation_requirements().is_empty()
        && plan.rejected_confirmations().is_empty()
        && !plan.actions().iter().any(|a| {
            matches!(
                a.kind,
                ReconciledActionKind::Manual { .. }
                    | ReconciledActionKind::Unavailable
                    | ReconciledActionKind::Conflict { .. }
                    | ReconciledActionKind::RequiresConfirmation { .. }
            )
        })
}

fn retained_pins(plan: &InstallPlan) -> BTreeMap<ProjectId, PinMode> {
    plan.actions()
        .iter()
        .filter_map(|action| {
            let pin = action.installed.as_ref()?.pin;
            (pin != PinMode::None).then_some((action.target.as_ref()?.project.clone(), pin))
        })
        .collect()
}

fn plan_is_executable(plan: &InstallPlan) -> bool {
    policy_permits_source_check(plan)
}

fn collect_plan_block_reasons(plan: &InstallPlan, out: &mut Vec<String>) {
    if plan.status() == PlanStatus::Blocked {
        out.push("plan_blocked".to_owned());
    }
    if !plan.graph().is_complete() {
        out.push("incomplete_dependency_graph".to_owned());
    }
    if !plan.confirmation_requirements().is_empty() {
        out.push("confirmation_required".to_owned());
    }
    for action in plan.actions() {
        match action.kind {
            ReconciledActionKind::Manual { .. } => out.push("manual_download_required".to_owned()),
            ReconciledActionKind::Unavailable => out.push("artifact_unavailable".to_owned()),
            ReconciledActionKind::Conflict { .. } => out.push("dependency_conflict".to_owned()),
            ReconciledActionKind::RequiresConfirmation { .. } => {
                out.push("confirmation_required".to_owned())
            }
            _ => {}
        }
    }
}

fn summarize_update_plan(plan: &InstallPlan) -> UpdatePlanChangeSummary {
    let mut s = UpdatePlanChangeSummary::default();
    for action in plan.actions() {
        match action.kind {
            ReconciledActionKind::Install => {
                if !action.selected_by_user {
                    s.new_dependencies_count += 1;
                }
            }
            ReconciledActionKind::Upgrade { .. } => {
                if action.selected_by_user {
                    s.upgrades_count += 1;
                } else {
                    s.changed_dependencies_count += 1;
                }
            }
            ReconciledActionKind::Downgrade { .. } | ReconciledActionKind::Replace { .. } => {
                if action.selected_by_user {
                    s.replacements_count += 1;
                } else {
                    s.changed_dependencies_count += 1;
                }
            }
            ReconciledActionKind::Keep => s.kept_count += 1,
            ReconciledActionKind::Conflict { .. } => s.conflict_count += 1,
            ReconciledActionKind::RequiresConfirmation { .. } => s.confirmation_required_count += 1,
            ReconciledActionKind::Manual { .. } => s.manual_route_count += 1,
            ReconciledActionKind::Unavailable => s.unavailable_count += 1,
            ReconciledActionKind::Remove { .. } => {}
        }
    }
    s
}

fn summarize_migration(
    items: &[MigrationItemAssessment],
    plan: &InstallPlan,
) -> MigrationChangeSummary {
    let mut s = MigrationChangeSummary {
        total_entries: items.len(),
        ..Default::default()
    };
    for item in items {
        match item.status {
            MigrationItemStatus::Keep => s.keep_count += 1,
            MigrationItemStatus::Upgrade => s.upgrade_count += 1,
            MigrationItemStatus::Downgrade => s.downgrade_count += 1,
            MigrationItemStatus::Replace => s.replace_count += 1,
            MigrationItemStatus::ReplaceWithAlternative => s.alternative_count += 1,
            MigrationItemStatus::Disabled => s.disable_count += 1,
            MigrationItemStatus::Removed => s.remove_count += 1,
            MigrationItemStatus::ManualResolution => s.manual_resolution_count += 1,
            MigrationItemStatus::ManualRoute => s.manual_route_count += 1,
            MigrationItemStatus::DisabledPreserved => s.disabled_preserved_count += 1,
            MigrationItemStatus::Missing => s.missing_count += 1,
        }
        if item.confirmation_required {
            s.confirmation_required_count += 1;
        }
    }
    for action in plan.actions() {
        match action.kind {
            ReconciledActionKind::Install => {
                if !action.selected_by_user {
                    s.new_dependencies_count += 1;
                }
            }
            ReconciledActionKind::Upgrade { .. }
            | ReconciledActionKind::Downgrade { .. }
            | ReconciledActionKind::Replace { .. } => {
                if !action.selected_by_user {
                    s.changed_dependencies_count += 1;
                }
            }
            ReconciledActionKind::Conflict { .. } => s.conflict_count += 1,
            _ => {}
        }
    }
    s
}

fn block_reason_code(reason: UpdateBlockReason) -> &'static str {
    match reason {
        UpdateBlockReason::PinnedVersion => "pinned_version",
        UpdateBlockReason::PinnedFile => "pinned_file",
        UpdateBlockReason::ManualFile => "manual_file",
        UpdateBlockReason::LocallyModified => "locally_modified",
        UpdateBlockReason::UntrackedFile => "untracked_file",
        UpdateBlockReason::UnknownOrigin => "unknown_origin",
        UpdateBlockReason::DisabledFile => "disabled_file",
        UpdateBlockReason::IndeterminateVersionOrder => "indeterminate_version_order",
        UpdateBlockReason::NoCompatibleVersion => "no_compatible_version",
        UpdateBlockReason::ManualDownloadRequired => "manual_download_required",
        UpdateBlockReason::MetadataUnavailable => "metadata_unavailable",
        UpdateBlockReason::SourceExcluded => "source_excluded",
        UpdateBlockReason::DependencyConflict => "dependency_conflict",
        UpdateBlockReason::ReverseDependencyConflict => "reverse_dependency_conflict",
        UpdateBlockReason::ProfileBusy => "profile_busy",
        UpdateBlockReason::ProfileNeedsRepair => "profile_needs_repair",
    }
}

#[cfg(test)]
mod tests;
