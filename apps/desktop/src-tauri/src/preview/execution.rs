//! One-shot handles for Rust-owned plans. No paths or file operations cross apply IPC.
use super::*;
use crate::install_engine::{ExecuteInstallRequest, InstallEngine, InstallPlanContext};
use modhub::{install::InstallTransactionView, providers::VersionReadScope};
use std::time::{Duration, Instant};

const OP: &str = "apply_installation";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyArgs {
    plan_id: Uuid,
    profile_id: Uuid,
    expected: FreshnessSnapshotDto,
}

pub(super) type PreviewResult = (InstallPlanDto, Option<Prepared>);

pub(super) struct Prepared {
    id: Uuid,
    created: Instant,
    request: ExecuteInstallRequest,
}

#[derive(Default)]
pub(super) struct Execution {
    pending: Option<Prepared>,
    running: Option<(Uuid, Uuid, Uuid)>,
}

impl Execution {
    pub(super) fn clear(&mut self) {
        self.pending = None
    }
    pub(super) fn invalidate(&mut self, revision: Uuid) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.request.plan.revision() == revision)
        {
            self.clear()
        }
    }
    pub(super) fn publish(&mut self, p: Prepared) {
        self.pending = Some(p)
    }
    pub(super) fn take(
        &mut self,
        args: ApplyArgs,
        memberships: Vec<Membership>,
    ) -> Result<ExecuteInstallRequest, AppError> {
        let stale = || AppError::new(ErrorCode::PlanStale, OP);
        let expected = parse_freshness_snapshot(args.expected, OP)?;
        if self.running.is_some() {
            return Err(AppError::new(ErrorCode::ProfileLocked, OP));
        }
        let p = self.pending.as_ref().ok_or_else(stale)?;
        if p.id != args.plan_id
            || p.request.profile_id != args.profile_id
            || p.created.elapsed() > Duration::from_secs(300)
            || expected != *p.request.plan.freshness()
            || !p.request.plan.verify_executable(&expected).is_fresh()
            || p.request.plan.status() != PlanStatus::FullyResolved
            || p.request.context.memberships != memberships
        {
            return Err(stale());
        }
        let mut request = self.pending.take().ok_or_else(stale)?.request;
        request.context.memberships = memberships;
        self.running = Some((args.plan_id, args.profile_id, expected.profile_revision));
        Ok(request)
    }
}

impl PreviewService {
    pub(crate) async fn apply(
        &self,
        args: ApplyArgs,
        engine: &InstallEngine,
        memberships: Vec<Membership>,
    ) -> Result<InstallTransactionView, AppError> {
        let token = self.closed.child_token();
        let request = self.execution.lock().unwrap().take(args, memberships)?;
        let result = engine.execute_plan(request, token).await;
        self.execution.lock().unwrap().running = None;
        result
    }
    pub(crate) fn matches_run(&self, id: Uuid, profile: ProfileId, revision: Uuid) -> bool {
        let state = self.execution.lock().unwrap();
        state.running == Some((id, profile.as_uuid(), revision))
    }
}

fn supported(kind: &ContentKind, loader: &Loader) -> bool {
    match kind {
        ContentKind::ResourcePack | ContentKind::DataPack => true,
        ContentKind::Mod | ContentKind::ShaderPack => !matches!(loader, Loader::Other(_)),
        _ => false,
    }
}

// Resolve the kind from the registered provider, never from a browser hint.
async fn enrich(
    selections: &[Selection],
    input: &mut ValidatedPreviewRequest,
    providers: &[Arc<dyn ContentProvider>],
    cancel: &CancellationToken,
) -> Result<(), AppError> {
    let mut scope = VersionReadScope::default();
    for root in selections {
        if cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }
        let source = root.project.0.source();
        if source == Source::Local
            || input
                .policy
                .allowed_sources
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&source))
        {
            continue;
        }
        let Some(provider) = providers.iter().find(|p| p.source() == source) else {
            continue;
        };
        let Ok(project) = provider.project(root.project.clone(), cancel.clone()).await else {
            continue;
        };
        if project.id != root.project {
            return Err(AppError::invalid_request(OP));
        }
        let kinds = project.kinds.unwrap_or_default();
        let [kind] = kinds.as_slice() else { continue };
        input
            .project_kinds
            .insert(root.project.clone(), kind.clone());
        let record = CompatMetadata {
            kind: Some(kind.clone()),
            ..Default::default()
        };
        input
            .metadata
            .insert(Subject::Project(root.project.clone()), vec![record.clone()]);
        input
            .metadata
            .insert(Subject::Version(root.version.clone()), vec![record.clone()]);
        if let Some(file) = &root.file
            && let Ok(details) = provider
                .version_details(root.version.clone(), &mut scope, cancel.clone())
                .await
            && details.version.project == root.project
            && details.version.id == root.version
            && details.files.iter().any(|f| f.id == *file)
        {
            let game_versions = details.version.game_versions.filter(|v| v.len() <= 128);
            input.metadata.insert(
                Subject::File(file.clone()),
                vec![CompatMetadata {
                    game_versions,
                    ..record
                }],
            );
        }
    }
    Ok(())
}

fn same_choices(
    saved: &[modhub::drafts::DraftRelationshipChoice],
    requested: &BTreeSet<RelationshipChoice>,
) -> bool {
    saved.len() == requested.len()
        && saved
            .iter()
            .map(|choice| choice.to_resolver_choice())
            .collect::<Option<BTreeSet<_>>>()
            .as_ref()
            == Some(requested)
}

fn matches_draft(
    input: &ValidatedPreviewRequest,
    pins: &BTreeMap<ProjectId, PinMode>,
    d: &modhub::drafts::PersistentDraft,
) -> bool {
    let p = &d.policy;
    d.profile_id == input.profile_id
        && d.draft_revision == input.revision
        && d.game_version == input.game_version.0.as_str()
        && d.loader == input.loader
        && d.loader_version == input.loader_version
        && input.side == Some(Side::Client)
        && d.side.map(Side::from) == input.side
        && d.java_version.is_none()
        && input.java_version.is_none()
        && d.datapack_world == input.datapack_world
        && d.pins.is_empty()
        && d.selections.len() == input.roots.len()
        && d.selections.iter().zip(&input.roots).all(|(s, r)| {
            s.project == r.project
                && s.version == r.version
                && s.file == r.file
                && pins.get(&r.project) == Some(&s.pin)
                && s.kind.as_ref() == input.project_kinds.get(&r.project)
        })
        && p.channels == input.policy.channels
        && p.preferred_source == input.policy.preferred_source
        && p.allow_source_alternatives == input.policy.allow_source_alternatives
        && p.replace_compatible_installed == input.policy.replace_compatible_installed
        && p.allowed_sources
            .as_ref()
            .map(|v| v.iter().copied().collect::<BTreeSet<_>>())
            == input.policy.allowed_sources
        && same_choices(&d.relationship_choices, &input.relationship_choices)
        && d.removals
            .iter()
            .cloned()
            .map(RemovalRequest::from)
            .eq(input.removals.iter().cloned())
}
pub(super) async fn prepare(
    mut input: ValidatedPreviewRequest,
    pins: Option<WorkspaceOptions>,
    providers: &[Arc<dyn ContentProvider>],
    memberships: &[Membership],
    storage: Option<&Storage>,
    cancel: CancellationToken,
) -> Result<PreviewResult, AppError> {
    let (Some(profile), Some((pins, preflight))) = (input.profile_id, pins) else {
        return execute_validated_preview(&input, providers, memberships, storage, cancel)
            .await
            .map(|dto| (dto, None));
    };
    if pins.len() != input.roots.len() {
        return Err(AppError::invalid_request(OP));
    }
    let pins: BTreeMap<_, _> = input
        .roots
        .iter()
        .zip(pins)
        .map(|(root, pin)| (root.project.clone(), PinMode::from(pin)))
        .collect();
    if pins.len() != input.roots.len() {
        return Err(AppError::invalid_request(OP));
    }

    let workspace = match storage
        .ok_or_else(|| AppError::invalid_request(OP))?
        .drafts()
        .get(Some(profile.as_uuid()))
        .await?
    {
        modhub::drafts::DraftLoadOutcome::Loaded(current)
            if !current.profile_revision_changed
                && matches_draft(&input, &pins, &current.draft) =>
        {
            Some(current.draft)
        }
        modhub::drafts::DraftLoadOutcome::NotFound
            if input.roots.is_empty() && input.removals.is_empty() =>
        {
            None
        }
        _ => return Err(AppError::new(ErrorCode::PlanStale, OP)),
    };
    input.metadata.clear();
    input.project_kinds.clear();
    input.java_version = None;
    enrich(&input.roots.clone(), &mut input, providers, &cancel).await?;
    let mut resolved = execute_validated_preview_plan(
        &input,
        providers,
        memberships,
        storage,
        cancel.clone(),
        workspace.as_ref(),
    )
    .await?;
    // One bounded pass over the resolver's exact dependency selections. Never promote
    // them to user roots or infer a destination from a filename.
    let deps: Vec<_> = resolved
        .0
        .actions()
        .iter()
        .filter_map(|a| a.target.as_ref())
        .filter(|s| s.file.is_some() && !resolved.2.contains_key(&s.project))
        .take(MAX_ROOTS)
        .cloned()
        .collect();
    if !deps.is_empty() {
        enrich(&deps, &mut input, providers, &cancel).await?;
        resolved = execute_validated_preview_plan(
            &input,
            providers,
            memberships,
            storage,
            cancel.clone(),
            workspace.as_ref(),
        )
        .await?;
    }
    if let (Some(check), Some(draft), Some(db)) = (preflight, workspace.as_ref(), storage)
        && resolved.0.status() == PlanStatus::PartiallyResolved
    {
        let saved = db.profiles().get(profile.as_uuid()).await?;
        if draft.profile_revision != Some(saved.revision)
            || resolved.0.freshness().profile_revision != saved.revision
        {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        // A numeric profile selection is a Java target, never a path to execute.
        input.java_version = saved
            .java_selection
            .filter(|s| s.parse::<u16>().is_ok_and(|n| n > 0 && n.to_string() == *s));
        let checked = check
            .enrich(&mut input, &resolved.0, &resolved.2, &cancel)
            .await?;
        resolved = execute_validated_preview_plan(
            &input,
            providers,
            memberships,
            storage,
            cancel.clone(),
            Some(draft),
        )
        .await?;
        if resolved.0.freshness().profile_revision != saved.revision
            || !matches!(db.drafts().get(Some(profile.as_uuid())).await?,modhub::drafts::DraftLoadOutcome::Loaded(current) if !current.profile_revision_changed && &current.draft==draft)
        {
            return Err(AppError::new(ErrorCode::PlanStale, OP));
        }
        if resolved.0.status() == PlanStatus::FullyResolved {
            checked.verify(&resolved.0, &resolved.2)?;
        }
    }
    let (plan, snapshot, kinds, world) = resolved;
    let mut dto = project_plan(&plan, &kinds, world.as_deref(), snapshot);
    let actionable = plan
        .actions()
        .iter()
        .any(|a| !matches!(a.kind, ReconciledActionKind::Keep));
    let supported_targets = plan.actions().iter().all(|action| match &action.kind {
        ReconciledActionKind::Keep | ReconciledActionKind::Remove { .. } => true,
        ReconciledActionKind::Install
        | ReconciledActionKind::Upgrade { .. }
        | ReconciledActionKind::Downgrade { .. }
        | ReconciledActionKind::Replace { .. } => action
            .target
            .as_ref()
            .and_then(|s| kinds.get(&s.project))
            .is_some_and(|kind| supported(kind, &plan.environment().loader)),
        _ => false,
    });
    if workspace.is_none()
        || !actionable
        || !supported_targets
        || dto.datapack_world_required
        || plan.status() != PlanStatus::FullyResolved
        || !plan.verify_executable(plan.freshness()).is_fresh()
        || input
            .roots
            .iter()
            .any(|root| root.file.is_none() || !input.project_kinds.contains_key(&root.project))
    {
        return Ok((dto, None));
    }
    let context = InstallPlanContext {
        workspace,
        pins,
        memberships: memberships.to_vec(),
        extra_metadata: input.metadata,
        project_kinds: kinds,
        removals: input.removals,
        confirmations: input.confirmations,
        datapack_world: world,
        expected_profile_revision: Some(plan.freshness().profile_revision),
        ..Default::default()
    };
    let id = Uuid::new_v4();
    dto.plan_id = Some(id);
    Ok((
        dto,
        Some(Prepared {
            id,
            created: Instant::now(),
            request: ExecuteInstallRequest {
                profile_id: profile.as_uuid(),
                plan,
                context,
            },
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_saved_choices_cannot_authorize_another_dependency() {
        let choice = |id: &str| -> modhub::drafts::DraftRelationshipChoice {
            serde_json::from_value(serde_json::json!({
            "origin":{"project":{"source":"modrinth","id":"root"}},
            "target":{"project":{"source":"modrinth","id":id}},
            "kind":"optional","context":{}
            }))
            .unwrap()
        };
        let a = choice("a");
        let b = choice("b");
        let requested = BTreeSet::from([
            a.to_resolver_choice().unwrap(),
            b.to_resolver_choice().unwrap(),
        ]);
        assert!(!same_choices(&[a.clone(), a.clone()], &requested));
        assert!(same_choices(&[b, a], &requested));
    }
    #[test]
    fn vanilla_destinations_are_limited_to_loader_independent_packs() {
        let vanilla = Loader::Other("vanilla".into());
        for kind in [
            ContentKind::Mod,
            ContentKind::Modpack,
            ContentKind::ShaderPack,
            ContentKind::World,
        ] {
            assert!(!supported(&kind, &vanilla))
        }
        for kind in [ContentKind::DataPack, ContentKind::ResourcePack] {
            assert!(supported(&kind, &vanilla))
        }
    }
    #[test]
    fn apply_never_accepts_client_operations() {
        let mut value = serde_json::json!({"plan_id":Uuid::new_v4(),"profile_id":Uuid::new_v4(),"expected":{"revision":Uuid::new_v4(),"profile_revision":Uuid::new_v4(),"snapshot_fingerprint":"0".repeat(64)}});
        assert!(serde_json::from_value::<ApplyArgs>(value.clone()).is_ok());
        for key in ["path", "url", "confirmed", "actions", "compatibility"] {
            value[key] = true.into();
            assert!(serde_json::from_value::<ApplyArgs>(value.clone()).is_err());
            value.as_object_mut().unwrap().remove(key);
        }
    }
}
