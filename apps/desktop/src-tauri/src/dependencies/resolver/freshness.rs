//! Deterministic snapshot fingerprinting, plan freshness checks, and
//! revision-scoped per-action confirmations.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    MAX_EXTRA_OBSERVATIONS, MAX_MEMBERSHIPS, ResolveRequest,
    compatibility::bounded_inputs,
    policy::{ChannelPolicy, InstallationPolicy, ManualReason, RelationshipChoice},
    reconcile::{
        InstalledArtifactRef, InstalledOrigin, InstalledRecord, MAX_CONFIRMATIONS, PinMode,
        ProposedAction, ReconciliationRequest, RemovalRequest, RemoveReason, ReplaceReason,
        normalize_entries,
    },
};
use crate::{
    dependencies::{
        DependencyObservation, EvidenceSource, EvidenceStatus, RelationContext, RelationKind,
        RelationOrigin, RelationTarget,
        compatibility::{
            Constraint, Environment, Inputs, Metadata as CompatMetadata, Side, Subject,
            versions::{Syntax, VersionOrder, VersionOrderUncertainty},
        },
        graph::Selection,
    },
    matching::{Artifact, catalog::Membership},
    providers::{ContentKind, FileId, Loader, ProjectId, Source, SourceError, SourceId, VersionId},
};

/// Canonical SHA-256 hex digest over all significant inputs of an install plan.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SnapshotFingerprint(pub String);

/// Canonical SHA-256 hex digest over one specific confirmation-gated action.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ActionFingerprint(pub String);

/// Freshness anchor linking an `InstallPlan` to an exact build revision and
/// normalized input snapshot. Used before execution to detect stale plans.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FreshnessSnapshot {
    pub revision: Uuid,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: SnapshotFingerprint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotIntegrity {
    pub complete: bool,
    pub stale: bool,
}

impl Default for SnapshotIntegrity {
    fn default() -> Self {
        Self {
            complete: true,
            stale: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StaleReason {
    RevisionMismatch {
        expected: Uuid,
        actual: Uuid,
    },
    ProfileRevisionMismatch {
        expected: Uuid,
        actual: Uuid,
    },
    InputsChanged {
        expected: SnapshotFingerprint,
        actual: SnapshotFingerprint,
    },
    MissingConfirmations {
        count: usize,
    },
    RejectedConfirmations {
        count: usize,
    },
    PlanBlocked,
    IncompleteSnapshot,
    ConcurrentModification,
    IncompleteGraph,
    UnavailableArtifacts {
        count: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FreshnessCheck {
    Fresh,
    Stale(Vec<StaleReason>),
}

impl FreshnessCheck {
    pub fn is_fresh(&self) -> bool {
        matches!(self, Self::Fresh)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ConfirmationReason {
    PinnedVersion,
    PinnedFile,
    ManualFile,
    UnknownOrigin,
    LocallyModified,
    UntrackedFile,
    IndeterminateVersionOrder,
    IncompleteReverseDependencies,
    SourceSwitch,
}

/// Token emitted by a preview plan for a single confirmation-gated action.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConfirmationToken {
    pub revision: Uuid,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: SnapshotFingerprint,
    pub action_fingerprint: ActionFingerprint,
}

impl ConfirmationToken {
    pub fn confirm(&self) -> ActionConfirmation {
        ActionConfirmation {
            token: self.clone(),
        }
    }
}

/// Caller-supplied confirmation bound to one exact token from a preview plan.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ActionConfirmation {
    pub token: ConfirmationToken,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmationRejection {
    StaleRevision,
    StaleSnapshot,
    ActionMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RejectedConfirmation {
    pub token: ConfirmationToken,
    pub reason: ConfirmationRejection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfirmationRequirement {
    pub token: ConfirmationToken,
    pub reasons: Vec<ConfirmationReason>,
}

pub fn build_context_state_digest(
    snapshot_fingerprint: Option<&str>,
    datapack_world: Option<&str>,
) -> Option<String> {
    if snapshot_fingerprint.is_none() && datapack_world.is_none() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"modhub.preview_context.v1\0");
    match snapshot_fingerprint {
        Some(fp) => {
            hasher.update([1u8]);
            hasher.update((fp.len() as u64).to_le_bytes());
            hasher.update(fp.as_bytes());
        }
        None => hasher.update([0u8]),
    }
    match datapack_world {
        Some(world) => {
            hasher.update([1u8]);
            hasher.update((world.len() as u64).to_le_bytes());
            hasher.update(world.as_bytes());
        }
        None => hasher.update([0u8]),
    }
    Some(hex::encode(hasher.finalize()))
}

/// Compute the deterministic `FreshnessSnapshot` for a reconciliation preview
/// or pre-execution freshness check without performing any I/O.
pub fn compute_freshness_snapshot(
    request: &ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    reconciliation: &ReconciliationRequest<'_>,
) -> Result<FreshnessSnapshot, SourceError> {
    compute_freshness_snapshot_with_state_digest(request, inputs, reconciliation, None)
}

/// Compute the deterministic `FreshnessSnapshot` binding an optional full
/// profile snapshot state digest (covering missing/disabled files, lockfile
/// health, and completeness) into `snapshot_fingerprint`.
pub fn compute_freshness_snapshot_with_state_digest(
    request: &ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    reconciliation: &ReconciliationRequest<'_>,
    state_digest: Option<&str>,
) -> Result<FreshnessSnapshot, SourceError> {
    const MAX_BOUNDED_NODES: usize = 2_048;
    if request.memberships.len() > MAX_MEMBERSHIPS
        || request.observations.len() > MAX_EXTRA_OBSERVATIONS
        || reconciliation.relationship_choices.len() > 64
        || reconciliation.confirmations.len() > MAX_CONFIRMATIONS
        || reconciliation.removals.len() > MAX_BOUNDED_NODES
        || !bounded_inputs(inputs)
    {
        return Err(SourceError::InvalidRequest);
    }
    let entries = normalize_entries(reconciliation.snapshot, inputs.installed, MAX_BOUNDED_NODES)?;
    if request.roots.len().saturating_add(entries.len()) > MAX_BOUNDED_NODES {
        return Err(SourceError::InvalidRequest);
    }
    let environment = Environment {
        game_version: request.game_version.clone(),
        loader: request.loader.clone(),
        loader_version: inputs.loader_version.clone(),
        java_version: inputs.java_version.clone(),
        side: inputs.side,
    };
    Ok(build_freshness_snapshot(
        request,
        &environment,
        &inputs.metadata,
        reconciliation.policy,
        reconciliation.relationship_choices,
        reconciliation.snapshot.profile_revision,
        &entries,
        reconciliation.removals,
        state_digest,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_freshness_snapshot(
    request: &ResolveRequest<'_>,
    environment: &Environment,
    metadata: &BTreeMap<Subject, Vec<CompatMetadata>>,
    policy: &InstallationPolicy,
    relationship_choices: &BTreeSet<RelationshipChoice>,
    profile_revision: Uuid,
    entries: &[InstalledRecord],
    removals: &[RemovalRequest],
    state_digest: Option<&str>,
) -> FreshnessSnapshot {
    let mut hasher = CanonicalHasher::new("modhub.install_plan.snapshot.v1");
    hasher.bytes(request.revision.as_bytes());
    hasher.bytes(profile_revision.as_bytes());
    hasher.environment(environment);
    hasher.policy(policy);

    let roots: BTreeSet<&Selection> = request.roots.iter().collect();
    hasher.usize(roots.len());
    for root in roots {
        hasher.selection(root);
    }

    let sorted_removals: BTreeSet<&RemovalRequest> = removals.iter().collect();
    hasher.usize(sorted_removals.len());
    for removal in sorted_removals {
        match removal {
            RemovalRequest::ByKey(key) => {
                hasher.tag("removal.key");
                hasher.str(key);
            }
            RemovalRequest::ByFile(file) => {
                hasher.tag("removal.file");
                hasher.file_id(file);
            }
        }
    }

    hasher.usize(relationship_choices.len());
    for choice in relationship_choices {
        hasher.relation_origin(&choice.origin);
        hasher.relation_target(&choice.target);
        hasher.relation_kind(&choice.kind);
        hasher.relation_context(&choice.context);
    }

    let mut memberships: Vec<(Option<Uuid>, Vec<&ProjectId>)> = request
        .memberships
        .iter()
        .map(canonical_membership)
        .collect();
    memberships.sort();
    memberships.dedup();
    hasher.usize(memberships.len());
    for (canonical, projects) in memberships {
        match canonical {
            Some(id) => {
                hasher.bool(true);
                hasher.bytes(id.as_bytes());
            }
            None => hasher.bool(false),
        }
        hasher.usize(projects.len());
        for project in projects {
            hasher.source_id(&project.0);
        }
    }

    // `entries` is already sorted by `key`, but sort keys defensively in case called directly.
    let mut sorted_entries: Vec<&InstalledRecord> = entries.iter().collect();
    sorted_entries.sort_by(|a, b| a.key.cmp(&b.key));
    hasher.usize(sorted_entries.len());
    for entry in sorted_entries {
        hasher.installed_record(entry);
    }

    hasher.usize(metadata.len());
    for (subject, records) in metadata {
        hasher.subject(subject);
        let mut record_hashes: Vec<String> = records
            .iter()
            .map(|record| {
                let mut sub = CanonicalHasher::new("modhub.compat.metadata.v1");
                sub.compat_metadata(record);
                sub.finish()
            })
            .collect();
        record_hashes.sort();
        hasher.usize(record_hashes.len());
        for digest in record_hashes {
            hasher.str(&digest);
        }
    }

    let mut obs_hashes: Vec<String> = request.observations.iter().map(hash_observation).collect();
    obs_hashes.sort();
    obs_hashes.dedup();
    hasher.usize(obs_hashes.len());
    for digest in obs_hashes {
        hasher.str(&digest);
    }

    if let Some(state_digest) = state_digest {
        hasher.tag("profile.snapshot.state_digest.v1");
        hasher.str(state_digest);
    }

    FreshnessSnapshot {
        revision: request.revision,
        profile_revision,
        snapshot_fingerprint: SnapshotFingerprint(hasher.finish()),
    }
}

pub(super) fn compute_action_fingerprint(
    proposed: &ProposedAction,
    installed: Option<&InstalledArtifactRef>,
    target: Option<&Selection>,
    target_filename: Option<&str>,
    target_version_number: Option<&str>,
    reasons: &[ConfirmationReason],
) -> ActionFingerprint {
    let mut hasher = CanonicalHasher::new("modhub.install_plan.action.v1");
    hasher.proposed_action(proposed);
    match installed {
        Some(entry) => {
            hasher.bool(true);
            hasher.str(&entry.key);
            hasher.opt_selection(entry.selection.as_ref());
            hasher.opt_str(entry.version_number.as_deref());
            hasher.str(&entry.filename);
            hasher.opt_str(entry.sha256.as_deref());
            hasher.bool(entry.in_lockfile);
            hasher.installed_origin(entry.origin);
            hasher.pin_mode(entry.pin);
            hasher.bool(entry.locally_modified);
        }
        None => hasher.bool(false),
    }
    hasher.opt_selection(target);
    hasher.opt_str(target_filename);
    hasher.opt_str(target_version_number);

    let sorted_reasons: BTreeSet<ConfirmationReason> = reasons.iter().copied().collect();
    hasher.usize(sorted_reasons.len());
    for reason in sorted_reasons {
        hasher.confirmation_reason(reason);
    }

    ActionFingerprint(hasher.finish())
}

fn canonical_membership(group: &Membership) -> (Option<Uuid>, Vec<&ProjectId>) {
    let mut projects: Vec<&ProjectId> = group.projects().collect();
    projects.sort();
    let canonical = projects
        .first()
        .and_then(|project| group.canonical_for(project))
        .map(Uuid::from);
    (canonical, projects)
}

fn hash_observation(obs: &DependencyObservation) -> String {
    let mut hasher = CanonicalHasher::new("modhub.dependency.observation.v1");
    hasher.relation_origin(&obs.origin);
    hasher.relation_target(&obs.target);
    hasher.relation_kind(&obs.kind);
    hasher.relation_context(&obs.context);
    hasher.evidence_source(obs.evidence_source);
    hasher.evidence_status(obs.evidence_status);
    hasher.provenance(&obs.provenance);
    hasher.finish()
}

struct CanonicalHasher {
    hasher: Sha256,
}

impl CanonicalHasher {
    fn new(domain: &str) -> Self {
        let mut this = Self {
            hasher: Sha256::new(),
        };
        this.tag(domain);
        this
    }

    fn tag(&mut self, value: &str) {
        self.bytes(value.as_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.hasher.update((bytes.len() as u64).to_le_bytes());
        self.hasher.update(bytes);
    }

    fn str(&mut self, value: &str) {
        self.bytes(value.as_bytes());
    }

    fn opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(text) => {
                self.bool(true);
                self.str(text);
            }
            None => self.bool(false),
        }
    }

    fn bool(&mut self, value: bool) {
        self.hasher.update([u8::from(value)]);
    }

    fn usize(&mut self, value: usize) {
        self.hasher.update((value as u64).to_le_bytes());
    }

    fn source(&mut self, source: Source) {
        let code = match source {
            Source::Modrinth => 1u8,
            Source::Curseforge => 2u8,
            Source::Local => 3u8,
        };
        self.hasher.update([code]);
    }

    fn source_id(&mut self, id: &SourceId) {
        match id {
            SourceId::Modrinth(key) => {
                self.source(Source::Modrinth);
                self.str(key.as_str());
            }
            SourceId::Curseforge(num) => {
                self.source(Source::Curseforge);
                self.bytes(&num.get().to_le_bytes());
            }
            SourceId::Local(key) => {
                self.source(Source::Local);
                self.str(key.as_str());
            }
        }
    }

    fn file_id(&mut self, id: &FileId) {
        self.source_id(&id.version.0);
        self.str(id.external_file.as_str());
    }

    fn selection(&mut self, sel: &Selection) {
        self.source_id(&sel.project.0);
        self.source_id(&sel.version.0);
        match &sel.file {
            Some(file) => {
                self.bool(true);
                self.file_id(file);
            }
            None => self.bool(false),
        }
    }

    fn opt_selection(&mut self, sel: Option<&Selection>) {
        match sel {
            Some(selection) => {
                self.bool(true);
                self.selection(selection);
            }
            None => self.bool(false),
        }
    }

    fn loader(&mut self, loader: &Loader) {
        match loader {
            Loader::Fabric => self.tag("loader.fabric"),
            Loader::Forge => self.tag("loader.forge"),
            Loader::NeoForge => self.tag("loader.neoforge"),
            Loader::Quilt => self.tag("loader.quilt"),
            Loader::Other(raw) => {
                self.tag("loader.other");
                self.str(raw);
            }
        }
    }

    fn side(&mut self, side: Side) {
        let code = match side {
            Side::Client => 1u8,
            Side::Server => 2u8,
        };
        self.hasher.update([code]);
    }

    fn environment(&mut self, env: &Environment) {
        self.str(env.game_version.0.as_str());
        self.loader(&env.loader);
        self.opt_str(env.loader_version.as_deref());
        self.opt_str(env.java_version.as_deref());
        match env.side {
            Some(side) => {
                self.bool(true);
                self.side(side);
            }
            None => self.bool(false),
        }
    }

    fn policy(&mut self, policy: &InstallationPolicy) {
        let channel = match policy.channels {
            ChannelPolicy::ReleaseOnly => 1u8,
            ChannelPolicy::IncludeBeta => 2u8,
            ChannelPolicy::IncludeAlpha => 3u8,
        };
        self.hasher.update([channel]);
        match &policy.allowed_sources {
            Some(sources) => {
                self.bool(true);
                self.usize(sources.len());
                for &source in sources {
                    self.source(source);
                }
            }
            None => self.bool(false),
        }
        match policy.preferred_source {
            Some(source) => {
                self.bool(true);
                self.source(source);
            }
            None => self.bool(false),
        }
        self.bool(policy.allow_source_alternatives);
        self.bool(policy.replace_compatible_installed);
    }

    fn installed_origin(&mut self, origin: InstalledOrigin) {
        let code = match origin {
            InstalledOrigin::Managed => 1u8,
            InstalledOrigin::Manual => 2u8,
            InstalledOrigin::Unknown => 3u8,
        };
        self.hasher.update([code]);
    }

    fn pin_mode(&mut self, pin: PinMode) {
        let code = match pin {
            PinMode::None => 0u8,
            PinMode::Version => 1u8,
            PinMode::File => 2u8,
        };
        self.hasher.update([code]);
    }

    fn installed_record(&mut self, record: &InstalledRecord) {
        self.str(&record.key);
        self.opt_selection(record.selection.as_ref());
        self.opt_str(record.version_number.as_deref());
        self.str(&record.filename);
        self.opt_str(record.sha256.as_deref());
        self.bool(record.in_lockfile);
        self.installed_origin(record.origin);
        self.pin_mode(record.pin);
        self.bool(record.locally_modified);
        self.bool(record.explicit);
        self.provenance(&record.provenance);
    }

    fn provenance(&mut self, prov: &crate::providers::Provenance) {
        self.opt_str(prov.api_version.as_deref());
        match prov.fetched_at_unix_ms {
            Some(ts) => {
                self.bool(true);
                self.bytes(&ts.to_le_bytes());
            }
            None => self.bool(false),
        }
        self.opt_str(prov.official_url.as_deref());
        self.usize(prov.source_metadata.len());
        for (key, value) in &prov.source_metadata {
            self.str(key);
            self.json_value(value);
        }
    }

    fn json_value(&mut self, value: &serde_json::Value) {
        match value {
            serde_json::Value::Null => self.tag("json.null"),
            serde_json::Value::Bool(b) => {
                self.tag("json.bool");
                self.bool(*b);
            }
            serde_json::Value::Number(n) => {
                self.tag("json.num");
                self.str(&n.to_string());
            }
            serde_json::Value::String(s) => {
                self.tag("json.str");
                self.str(s);
            }
            serde_json::Value::Array(items) => {
                self.tag("json.arr");
                self.usize(items.len());
                for item in items {
                    self.json_value(item);
                }
            }
            serde_json::Value::Object(map) => {
                self.tag("json.obj");
                self.usize(map.len());
                let sorted: BTreeMap<&str, &serde_json::Value> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                for (k, v) in sorted {
                    self.str(k);
                    self.json_value(v);
                }
            }
        }
    }

    fn artifact(&mut self, artifact: &Artifact) {
        match artifact {
            Artifact::Version(VersionId(id)) => {
                self.tag("artifact.version");
                self.source_id(id);
            }
            Artifact::File(file) => {
                self.tag("artifact.file");
                self.file_id(file);
            }
        }
    }

    fn relation_origin(&mut self, origin: &RelationOrigin) {
        self.source_id(&origin.project.0);
        match &origin.artifact {
            Some(artifact) => {
                self.bool(true);
                self.artifact(artifact);
            }
            None => self.bool(false),
        }
    }

    fn relation_target(&mut self, target: &RelationTarget) {
        match &target.project {
            Some(project) => {
                self.bool(true);
                self.source_id(&project.0);
            }
            None => self.bool(false),
        }
        match &target.artifact {
            Some(artifact) => {
                self.bool(true);
                self.artifact(artifact);
            }
            None => self.bool(false),
        }
        self.opt_str(target.filename.as_deref());
        self.opt_str(target.declared_mod_id.as_deref());
    }

    fn relation_kind(&mut self, kind: &RelationKind) {
        match kind {
            RelationKind::Required => self.tag("kind.required"),
            RelationKind::Optional => self.tag("kind.optional"),
            RelationKind::Recommended => self.tag("kind.recommended"),
            RelationKind::Incompatible => self.tag("kind.incompatible"),
            RelationKind::Embedded => self.tag("kind.embedded"),
            RelationKind::Addon => self.tag("kind.addon"),
            RelationKind::Dependent => self.tag("kind.dependent"),
            RelationKind::Mention => self.tag("kind.mention"),
            RelationKind::Ambiguous => self.tag("kind.ambiguous"),
            RelationKind::NotRequired => self.tag("kind.not_required"),
            RelationKind::Unknown(raw) => {
                self.tag("kind.unknown");
                self.str(raw);
            }
        }
    }

    fn syntax(&mut self, syntax: Syntax) {
        let code = match syntax {
            Syntax::Literal => 1u8,
            Syntax::Fabric => 2u8,
            Syntax::Quilt => 3u8,
            Syntax::Maven => 4u8,
        };
        self.hasher.update([code]);
    }

    fn relation_context(&mut self, ctx: &RelationContext) {
        match &ctx.game_versions {
            Some(versions) => {
                self.bool(true);
                let sorted: BTreeSet<&str> = versions.iter().map(|v| v.0.as_str()).collect();
                self.usize(sorted.len());
                for v in sorted {
                    self.str(v);
                }
            }
            None => self.bool(false),
        }
        match &ctx.loaders {
            Some(loaders) => {
                self.bool(true);
                let sorted: BTreeSet<&Loader> = loaders.iter().collect();
                self.usize(sorted.len());
                for loader in sorted {
                    self.loader(loader);
                }
            }
            None => self.bool(false),
        }
        self.opt_str(ctx.version_constraint.as_deref());
        match ctx.constraint_syntax {
            Some(syntax) => {
                self.bool(true);
                self.syntax(syntax);
            }
            None => self.bool(false),
        }
        match &ctx.sides {
            Some(sides) => {
                self.bool(true);
                let sorted: BTreeSet<Side> = sides.iter().copied().collect();
                self.usize(sorted.len());
                for side in sorted {
                    self.side(side);
                }
            }
            None => self.bool(false),
        }
    }

    fn evidence_source(&mut self, source: EvidenceSource) {
        let code = match source {
            EvidenceSource::OfficialApi => 1u8,
            EvidenceSource::FileMetadata => 2u8,
            EvidenceSource::LocalDescriptor => 3u8,
            EvidenceSource::OfficialLink => 4u8,
            EvidenceSource::ProjectDescription => 5u8,
            EvidenceSource::Indirect => 6u8,
            EvidenceSource::UserConfirmation => 7u8,
        };
        self.hasher.update([code]);
    }

    fn evidence_status(&mut self, status: EvidenceStatus) {
        let code = match status {
            EvidenceStatus::Declared => 1u8,
            EvidenceStatus::Confirmed => 2u8,
            EvidenceStatus::Inferred => 3u8,
            EvidenceStatus::Unknown => 4u8,
            EvidenceStatus::Contradictory => 5u8,
        };
        self.hasher.update([code]);
    }

    fn subject(&mut self, subject: &Subject) {
        match subject {
            Subject::Project(project) => {
                self.tag("subject.project");
                self.source_id(&project.0);
            }
            Subject::Version(version) => {
                self.tag("subject.version");
                self.source_id(&version.0);
            }
            Subject::File(file) => {
                self.tag("subject.file");
                self.file_id(file);
            }
        }
    }

    fn constraints(&mut self, list: Option<&Vec<Constraint>>) {
        match list {
            Some(items) => {
                self.bool(true);
                let mut sorted: Vec<(Syntax, &str)> = items
                    .iter()
                    .map(|c| (c.syntax, c.expression.as_str()))
                    .collect();
                sorted.sort();
                self.usize(sorted.len());
                for (syntax, expr) in sorted {
                    self.syntax(syntax);
                    self.str(expr);
                }
            }
            None => self.bool(false),
        }
    }

    fn content_kind(&mut self, kind: &ContentKind) {
        match kind {
            ContentKind::Mod => self.tag("ck.mod"),
            ContentKind::ResourcePack => self.tag("ck.resource_pack"),
            ContentKind::ShaderPack => self.tag("ck.shader_pack"),
            ContentKind::DataPack => self.tag("ck.data_pack"),
            ContentKind::World => self.tag("ck.world"),
            ContentKind::Modpack => self.tag("ck.modpack"),
            ContentKind::Other(raw) => {
                self.tag("ck.other");
                self.str(raw);
            }
        }
    }

    fn compat_metadata(&mut self, meta: &CompatMetadata) {
        match &meta.kind {
            Some(kind) => {
                self.bool(true);
                self.content_kind(kind);
            }
            None => self.bool(false),
        }
        match &meta.game_versions {
            Some(versions) => {
                self.bool(true);
                let sorted: BTreeSet<&str> = versions.iter().map(|v| v.0.as_str()).collect();
                self.usize(sorted.len());
                for v in sorted {
                    self.str(v);
                }
            }
            None => self.bool(false),
        }
        self.constraints(meta.game_constraints.as_ref());
        match &meta.loaders {
            Some(loaders) => {
                self.bool(true);
                let sorted: BTreeSet<&Loader> = loaders.iter().collect();
                self.usize(sorted.len());
                for loader in sorted {
                    self.loader(loader);
                }
            }
            None => self.bool(false),
        }
        self.constraints(meta.loader_versions.as_ref());
        self.constraints(meta.java_versions.as_ref());
        match &meta.sides {
            Some(sides) => {
                self.bool(true);
                let sorted: BTreeSet<Side> = sides.iter().copied().collect();
                self.usize(sorted.len());
                for side in sorted {
                    self.side(side);
                }
            }
            None => self.bool(false),
        }
        if let Some(artifact) = &meta.artifact {
            self.tag("artifact.v1");
            self.str(&serde_json::to_string(artifact).expect("serializable descriptor evidence"));
        }
        match &meta.mod_ids {
            Some(ids) => {
                self.bool(true);
                let sorted: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
                self.usize(sorted.len());
                for id in sorted {
                    self.str(id);
                }
            }
            None => self.bool(false),
        }
    }

    fn version_order(&mut self, order: VersionOrder) {
        match order {
            VersionOrder::Upgrade => self.tag("order.upgrade"),
            VersionOrder::Downgrade => self.tag("order.downgrade"),
            VersionOrder::Same => self.tag("order.same"),
            VersionOrder::Indeterminate(reason) => {
                self.tag("order.indeterminate");
                let code = match reason {
                    VersionOrderUncertainty::MissingVersionNumber => 1u8,
                    VersionOrderUncertainty::UnsupportedFormat => 2u8,
                    VersionOrderUncertainty::EquivalentPrecedence => 3u8,
                    VersionOrderUncertainty::UnsupportedLoaderScheme => 4u8,
                };
                self.hasher.update([code]);
            }
        }
    }

    fn proposed_action(&mut self, action: &ProposedAction) {
        match action {
            ProposedAction::Upgrade { order } => {
                self.tag("proposed.upgrade");
                self.version_order(*order);
            }
            ProposedAction::Downgrade { order } => {
                self.tag("proposed.downgrade");
                self.version_order(*order);
            }
            ProposedAction::Replace { reason, order } => {
                self.tag("proposed.replace");
                let code = match reason {
                    ReplaceReason::UserSelection => 1u8,
                    ReplaceReason::DependencyConflict => 2u8,
                    ReplaceReason::PolicyReplacement => 3u8,
                    ReplaceReason::FileChanged => 4u8,
                    ReplaceReason::SourceSwitch => 5u8,
                    ReplaceReason::IndeterminateOrder => 6u8,
                };
                self.hasher.update([code]);
                self.version_order(*order);
            }
            ProposedAction::Remove { reason } => {
                self.tag("proposed.remove");
                let code = match reason {
                    RemoveReason::UserRequested => 1u8,
                };
                self.hasher.update([code]);
            }
            ProposedAction::Manual { reason } => {
                self.tag("proposed.manual");
                let code = match reason {
                    ManualReason::DistributionRestricted => 1u8,
                    ManualReason::SourcePolicyUnverified => 2u8,
                    ManualReason::DirectUrlMissing => 3u8,
                    ManualReason::DirectUrlRejected => 4u8,
                    ManualReason::AutomaticDownloadUnavailable => 5u8,
                };
                self.hasher.update([code]);
            }
        }
    }

    fn confirmation_reason(&mut self, reason: ConfirmationReason) {
        let code = match reason {
            ConfirmationReason::PinnedVersion => 1u8,
            ConfirmationReason::PinnedFile => 2u8,
            ConfirmationReason::ManualFile => 3u8,
            ConfirmationReason::UnknownOrigin => 4u8,
            ConfirmationReason::LocallyModified => 5u8,
            ConfirmationReason::UntrackedFile => 6u8,
            ConfirmationReason::IndeterminateVersionOrder => 7u8,
            ConfirmationReason::IncompleteReverseDependencies => 8u8,
            ConfirmationReason::SourceSwitch => 9u8,
        };
        self.hasher.update([code]);
    }

    fn finish(self) -> String {
        hex::encode(self.hasher.finalize())
    }
}
