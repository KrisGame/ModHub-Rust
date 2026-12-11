//! Installed state reconciliation, lockfile/pin protection, reverse dependency
//! impact analysis, and revision-scoped confirmation handling.
//!
//! All operations are strictly read-only and operate on in-memory snapshots.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    MAX_EXTRA_OBSERVATIONS, MAX_MEMBERSHIPS, Metadata, Resolution, ResolveRequest, Resolver,
    alternatives, applies,
    compatibility::bounded_inputs,
    freshness::{
        ActionConfirmation, ActionFingerprint, ConfirmationReason, ConfirmationRejection,
        ConfirmationRequirement, ConfirmationToken, FreshnessSnapshot, RejectedConfirmation,
        SnapshotIntegrity, build_freshness_snapshot, compute_action_fingerprint,
    },
    matching_identities,
    metadata::MAX_OBSERVATIONS_PER_NODE,
    policy::{InstallationPolicy, ManualReason, PolicyContext, RelationshipChoice, manual_route},
    preview::{DownloadEstimate, FileAction, InstallPlan, ManualDownload, PlanStatus, PlannedFile},
    role, selection_for,
};
use crate::{
    dependencies::{
        DependencyObservation, EvidenceSource, EvidenceStatus, ProjectIdentity, RelationKind,
        RelationTarget,
        compatibility::{
            Environment, GraphAssessment, Inputs, State,
            versions::{Syntax, Verdict, VersionOrder, compare_versions},
        },
        evaluation::{AssessedRelationship, evaluate_for_resolution},
        graph::{DependencyGraph, EdgeId, EdgeRole, Limit, Node, NodeId, Problem, Selection},
        literal_version_constraint,
    },
    matching::{Artifact, CanonicalProjectId},
    providers::{
        DownloadAccess, File, FileId, Loader, ProjectId, Provenance, Source, SourceError, SourceId,
        VersionId, with_cancellation,
    },
};

const MAX_KEY_LEN: usize = 512;
const MAX_FILENAME_LEN: usize = 512;
const MAX_VERSION_LEN: usize = 1_024;
const MAX_HASH_LEN: usize = 128;
pub(super) const MAX_CONFIRMATIONS: usize = 256;
const MAX_PROTECTED_PROBES: usize = 8;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstalledOrigin {
    Managed,
    Manual,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PinMode {
    #[default]
    None,
    Version,
    File,
}

/// Minimal read-only snapshot entry for one installed file in a profile/lockfile.
#[derive(Clone, Debug, PartialEq)]
pub struct InstalledRecord {
    pub key: String,
    pub selection: Option<Selection>,
    pub version_number: Option<String>,
    pub filename: String,
    pub sha256: Option<String>,
    pub in_lockfile: bool,
    pub origin: InstalledOrigin,
    pub pin: PinMode,
    pub locally_modified: bool,
    pub explicit: bool,
    pub provenance: Provenance,
}

/// Read-only snapshot of a profile's installed files and lockfile state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstalledSnapshot {
    pub profile_revision: Uuid,
    pub entries: Vec<InstalledRecord>,
}

/// Explicit caller request to remove a specific installed file from the profile.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RemovalRequest {
    ByKey(String),
    ByFile(FileId),
}

/// Full read-only reconciliation parameters for `Resolver::preview_reconciliation`.
#[derive(Clone)]
pub struct ReconciliationRequest<'a> {
    pub policy: &'a InstallationPolicy,
    pub relationship_choices: &'a BTreeSet<RelationshipChoice>,
    pub snapshot: &'a InstalledSnapshot,
    pub removals: &'a [RemovalRequest],
    pub confirmations: &'a [ActionConfirmation],
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ReverseDependencyCoverage {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CoverageGapReason {
    UnknownOrigin,
    UntrackedWithoutMetadata,
    LocallyModifiedMetadata,
    SourceExcluded(Source),
    MetadataUnavailable(Problem),
    UncertainRelationship(Problem),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoverageGap {
    pub installed_key: String,
    pub selection: Option<Selection>,
    pub reason: CoverageGapReason,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DependentKind {
    DirectRequired,
    TransitiveRequired,
    VersionConstraintMismatch,
    ExplicitIncompatibility,
    OptionalConstraintMismatch,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DependentImpact {
    pub installed_key: String,
    pub selection: Selection,
    pub kind: DependentKind,
    /// Explanation chain from the affected dependent down to the target artifact.
    pub chain: Vec<Selection>,
    pub constraint: Option<String>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReverseDependencyImpact {
    pub coverage: ReverseDependencyCoverage,
    pub dependents: Vec<DependentImpact>,
    pub coverage_gaps: Vec<CoverageGap>,
}

impl ReverseDependencyImpact {
    pub fn has_breaking_dependents(&self) -> bool {
        self.dependents.iter().any(|dep| {
            matches!(
                dep.kind,
                DependentKind::DirectRequired
                    | DependentKind::TransitiveRequired
                    | DependentKind::VersionConstraintMismatch
                    | DependentKind::ExplicitIncompatibility
            )
        })
    }

    pub fn confirmed_no_dependents(&self) -> bool {
        self.coverage == ReverseDependencyCoverage::Complete && !self.has_breaking_dependents()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledArtifactRef {
    pub key: String,
    pub selection: Option<Selection>,
    pub version_number: Option<String>,
    pub filename: String,
    pub sha256: Option<String>,
    pub in_lockfile: bool,
    pub origin: InstalledOrigin,
    pub pin: PinMode,
    pub locally_modified: bool,
    pub provenance: Provenance,
}

impl From<&InstalledRecord> for InstalledArtifactRef {
    fn from(entry: &InstalledRecord) -> Self {
        Self {
            key: entry.key.clone(),
            selection: entry.selection.clone(),
            version_number: entry.version_number.clone(),
            filename: entry.filename.clone(),
            sha256: entry.sha256.clone(),
            in_lockfile: entry.in_lockfile,
            origin: entry.origin,
            pin: entry.pin,
            locally_modified: entry.locally_modified,
            provenance: entry.provenance.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ReplaceReason {
    UserSelection,
    DependencyConflict,
    PolicyReplacement,
    FileChanged,
    SourceSwitch,
    IndeterminateOrder,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RemoveReason {
    UserRequested,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ConflictReason {
    RequiredByInstalledDependents,
    ProtectedFileConflict,
    VersionConflict,
    IncompatibleArtifact,
    AmbiguousIdentity,
    UnresolvedDependency,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ActionCause {
    UserSelection,
    RequiredDependency,
    CompatibleInstalledPreserved,
    ProtectedInstalledPreserved,
    VersionUpgrade,
    VersionDowngrade,
    ConflictingDependencyReplacement,
    PolicyReplacement,
    UserRequestedRemoval,
    ManualDownloadRequired,
    ConfirmationRequired,
    UnresolvedConflict,
    ArtifactUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProposedAction {
    Upgrade {
        order: VersionOrder,
    },
    Downgrade {
        order: VersionOrder,
    },
    Replace {
        reason: ReplaceReason,
        order: VersionOrder,
    },
    Remove {
        reason: RemoveReason,
    },
    Manual {
        reason: ManualReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconciledActionKind {
    Install,
    Keep,
    Upgrade {
        order: VersionOrder,
    },
    Downgrade {
        order: VersionOrder,
    },
    Replace {
        reason: ReplaceReason,
        order: VersionOrder,
    },
    Remove {
        reason: RemoveReason,
    },
    Manual {
        reason: ManualReason,
    },
    RequiresConfirmation {
        proposed: ProposedAction,
    },
    Conflict {
        reasons: Vec<ConflictReason>,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReconciledAction {
    pub kind: ReconciledActionKind,
    pub node: Option<NodeId>,
    pub installed: Option<InstalledArtifactRef>,
    pub target: Option<Selection>,
    pub target_file: Option<File>,
    pub target_version_number: Option<String>,
    pub selected_by_user: bool,
    pub required_by: Vec<EdgeId>,
    pub causes: Vec<ActionCause>,
    pub confirmation: Option<ConfirmationRequirement>,
    pub confirmed: bool,
    pub reverse_impact: Option<ReverseDependencyImpact>,
    pub manual_download: Option<ManualDownload>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrphanSuggestion {
    pub installed: InstalledArtifactRef,
    pub reverse_impact: ReverseDependencyImpact,
}

fn synthetic_key(selection: &Selection) -> String {
    let source = match selection.project.0.source() {
        Source::Modrinth => "modrinth",
        Source::Curseforge => "curseforge",
        Source::Local => "local",
    };
    let version = match &selection.version.0 {
        SourceId::Modrinth(k) | SourceId::Local(k) => k.as_str().to_owned(),
        SourceId::Curseforge(n) => n.get().to_string(),
    };
    let file = selection
        .file
        .as_ref()
        .map(|f| f.external_file.as_str())
        .unwrap_or("unknown");
    format!("{source}:{version}:{file}")
}

fn validate_selection(sel: &Selection) -> bool {
    sel.project.0.source() == sel.version.0.source()
        && sel
            .file
            .as_ref()
            .is_some_and(|file| file.version == sel.version)
}

pub(super) fn normalize_entries(
    snapshot: &InstalledSnapshot,
    inputs_installed: &[Selection],
    max_entries: usize,
) -> Result<Vec<InstalledRecord>, SourceError> {
    for sel in inputs_installed {
        if !validate_selection(sel) {
            return Err(SourceError::InvalidRequest);
        }
    }

    let mut entries = if snapshot.entries.is_empty() && !inputs_installed.is_empty() {
        let mut derived = Vec::with_capacity(inputs_installed.len());
        let mut seen = BTreeSet::new();
        for sel in inputs_installed {
            let file = sel.file.as_ref().ok_or(SourceError::InvalidRequest)?;
            if !seen.insert(file.clone()) {
                continue;
            }
            derived.push(InstalledRecord {
                key: synthetic_key(sel),
                selection: Some(sel.clone()),
                version_number: None,
                filename: file.external_file.as_str().to_owned(),
                sha256: None,
                in_lockfile: true,
                origin: InstalledOrigin::Managed,
                pin: PinMode::None,
                locally_modified: false,
                explicit: true,
                provenance: Provenance::default(),
            });
        }
        derived
    } else {
        snapshot.entries.clone()
    };

    if entries.len() > max_entries {
        return Err(SourceError::InvalidRequest);
    }

    let mut seen_keys = BTreeSet::new();
    let mut seen_files = BTreeSet::new();
    for entry in &entries {
        if entry.key.is_empty()
            || entry.key.len() > MAX_KEY_LEN
            || entry.filename.is_empty()
            || entry.filename.len() > MAX_FILENAME_LEN
            || entry
                .version_number
                .as_ref()
                .is_some_and(|v| v.len() > MAX_VERSION_LEN)
            || entry
                .sha256
                .as_ref()
                .is_some_and(|h| h.len() > MAX_HASH_LEN)
            || !seen_keys.insert(entry.key.clone())
        {
            return Err(SourceError::InvalidRequest);
        }
        if let Some(sel) = &entry.selection {
            if !validate_selection(sel) {
                return Err(SourceError::InvalidRequest);
            }
            let file = sel.file.as_ref().expect("validated exact file");
            if !seen_files.insert(file.clone()) {
                return Err(SourceError::InvalidRequest);
            }
        }
    }

    if !snapshot.entries.is_empty() && !inputs_installed.is_empty() {
        for sel in inputs_installed {
            let file = sel.file.as_ref().ok_or(SourceError::InvalidRequest)?;
            if !seen_files.contains(file) {
                return Err(SourceError::InvalidRequest);
            }
        }
    }

    entries.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(entries)
}

#[derive(Clone)]
struct InstalledMeta {
    version_number: Option<String>,
    relationships: Vec<AssessedRelationship>,
    gaps: Vec<CoverageGap>,
    analyzed: bool,
}

#[derive(Clone)]
struct ReplacementTarget {
    selection: Selection,
    version_number: Option<String>,
    filename: String,
    relationships: Vec<AssessedRelationship>,
}

struct ReplacementOutcome {
    proposed: ProposedAction,
    order: VersionOrder,
    reason: ReplaceReason,
    target: Selection,
    target_version_number: Option<String>,
    reverse_impact: ReverseDependencyImpact,
    confirmation: Option<ConfirmationRequirement>,
    confirmed: bool,
    conflict: bool,
}

struct RemovalOutcome {
    reverse_impact: ReverseDependencyImpact,
    confirmation: Option<ConfirmationRequirement>,
    confirmed: bool,
    conflict: bool,
}

fn resolve_identity(
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    project: &ProjectId,
) -> Result<ProjectIdentity, Problem> {
    match identities.get(project) {
        Some(Some(id)) => Ok(ProjectIdentity::Canonical(*id)),
        Some(None) => Err(Problem::AmbiguousIdentity),
        None => Ok(ProjectIdentity::Source(project.clone())),
    }
}

fn protection_reasons(
    entry: &InstalledRecord,
    is_removal: bool,
    version_changed: bool,
    file_changed: bool,
) -> BTreeSet<ConfirmationReason> {
    let mut reasons = BTreeSet::new();
    if entry.pin == PinMode::File && (is_removal || file_changed || version_changed) {
        reasons.insert(ConfirmationReason::PinnedFile);
    }
    if entry.pin == PinMode::Version && (is_removal || version_changed) {
        reasons.insert(ConfirmationReason::PinnedVersion);
    }
    match entry.origin {
        InstalledOrigin::Manual => {
            reasons.insert(ConfirmationReason::ManualFile);
        }
        InstalledOrigin::Unknown => {
            reasons.insert(ConfirmationReason::UnknownOrigin);
        }
        InstalledOrigin::Managed => {}
    }
    if entry.locally_modified {
        reasons.insert(ConfirmationReason::LocallyModified);
    }
    if !entry.in_lockfile {
        reasons.insert(ConfirmationReason::UntrackedFile);
    }
    reasons
}

fn is_unprotected_managed(entry: &InstalledRecord) -> bool {
    entry.in_lockfile
        && entry.origin == InstalledOrigin::Managed
        && entry.pin == PinMode::None
        && !entry.locally_modified
}

fn constraint_syntax_for(loader: &Loader, raw: &str, explicit: Option<Syntax>) -> Syntax {
    explicit.unwrap_or_else(|| {
        if literal_version_constraint(raw).is_some() {
            Syntax::Literal
        } else {
            match loader {
                Loader::Fabric => Syntax::Fabric,
                Loader::Quilt => Syntax::Quilt,
                Loader::Forge | Loader::NeoForge => Syntax::Maven,
                Loader::Other(_) => Syntax::Literal,
            }
        }
    })
}

fn target_matches_selection(
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    target: &RelationTarget,
    selection: &Selection,
    filename: &str,
    allow_source_alternatives: bool,
) -> Result<bool, Problem> {
    if let Some(project) = &target.project {
        let exact =
            target.artifact.is_some() || target.filename.is_some() || !allow_source_alternatives;
        if exact {
            if selection.project != *project {
                return Ok(false);
            }
        } else {
            let lhs = resolve_identity(identities, project)?;
            let rhs = resolve_identity(identities, &selection.project)?;
            if lhs != rhs {
                return Ok(false);
            }
        }
    } else if target.artifact.is_none() {
        return Ok(false);
    }
    let artifact_ok = match &target.artifact {
        None => true,
        Some(Artifact::Version(ver)) => selection.version == *ver,
        Some(Artifact::File(file)) => selection.file.as_ref() == Some(file),
    };
    let filename_ok = target
        .filename
        .as_ref()
        .is_none_or(|expected| expected == filename);
    Ok(artifact_ok && filename_ok)
}

async fn collect_installed_meta(
    entries: &[InstalledRecord],
    request: &ResolveRequest<'_>,
    environment: &Environment,
    policy: &InstallationPolicy,
    metadata: &mut Metadata<'_>,
) -> Result<Vec<InstalledMeta>, SourceError> {
    let mut obs_by_project: BTreeMap<&ProjectId, Vec<&DependencyObservation>> = BTreeMap::new();
    for obs in request.observations {
        obs_by_project
            .entry(&obs.origin.project)
            .or_default()
            .push(obs);
    }

    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        if metadata.cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        let Some(sel) = &entry.selection else {
            let reason = if entry.origin == InstalledOrigin::Unknown {
                CoverageGapReason::UnknownOrigin
            } else {
                CoverageGapReason::UntrackedWithoutMetadata
            };
            result.push(InstalledMeta {
                version_number: entry.version_number.clone(),
                relationships: Vec::new(),
                gaps: vec![CoverageGap {
                    installed_key: entry.key.clone(),
                    selection: None,
                    reason,
                }],
                analyzed: false,
            });
            continue;
        };

        let source = sel.project.0.source();
        let mut gaps = Vec::new();
        let mut observations = Vec::new();
        let mut version_number = entry.version_number.clone();
        let mut analyzed = false;

        if entry.locally_modified {
            // Locally modified files have diverged from their remote lockfile artifact:
            // never merge unmodified remote dependencies or overwrite local version_number.
            gaps.push(CoverageGap {
                installed_key: entry.key.clone(),
                selection: Some(sel.clone()),
                reason: CoverageGapReason::LocallyModifiedMetadata,
            });
        } else if !policy.permits(source) {
            gaps.push(CoverageGap {
                installed_key: entry.key.clone(),
                selection: Some(sel.clone()),
                reason: CoverageGapReason::SourceExcluded(source),
            });
        } else {
            match metadata.details(&sel.version).await {
                Ok(details) => {
                    if details.version.project != sel.project {
                        gaps.push(CoverageGap {
                            installed_key: entry.key.clone(),
                            selection: Some(sel.clone()),
                            reason: CoverageGapReason::MetadataUnavailable(
                                Problem::AmbiguousIdentity,
                            ),
                        });
                    } else {
                        analyzed = true;
                        if details.version.version_number.is_some() {
                            version_number = details.version.version_number.clone();
                        }
                        for decl in &details.dependencies {
                            match DependencyObservation::from_provider(
                                &sel.project,
                                &sel.version,
                                decl.clone(),
                            ) {
                                Ok(obs) => observations.push(obs),
                                Err(err) => gaps.push(CoverageGap {
                                    installed_key: entry.key.clone(),
                                    selection: Some(sel.clone()),
                                    reason: CoverageGapReason::MetadataUnavailable(
                                        Problem::Provider(err),
                                    ),
                                }),
                            }
                        }
                    }
                }
                Err(Problem::Provider(SourceError::Cancelled)) => {
                    return Err(SourceError::Cancelled);
                }
                Err(problem) => {
                    gaps.push(CoverageGap {
                        installed_key: entry.key.clone(),
                        selection: Some(sel.clone()),
                        reason: CoverageGapReason::MetadataUnavailable(problem),
                    });
                }
            }
        }

        if let Some(extras) = obs_by_project.get(&sel.project) {
            for extra in extras {
                if observations.len() == MAX_OBSERVATIONS_PER_NODE {
                    gaps.push(CoverageGap {
                        installed_key: entry.key.clone(),
                        selection: Some(sel.clone()),
                        reason: CoverageGapReason::MetadataUnavailable(Problem::Limit(
                            Limit::Payload,
                        )),
                    });
                    break;
                }
                observations.push((*extra).clone());
            }
        }

        let file_id = sel.file.as_ref().expect("validated exact file");
        observations.retain(|obs| {
            let in_scope = match &obs.origin.artifact {
                None => true,
                Some(Artifact::Version(version)) => version == &sel.version,
                Some(Artifact::File(file)) => file == file_id,
            };
            in_scope
                && applies(&obs.context, request)
                && obs.context.sides.as_ref().is_none_or(|sides| {
                    sides.is_empty() || environment.side.is_none_or(|side| sides.contains(&side))
                })
        });

        if entry.locally_modified
            && observations
                .iter()
                .any(|obs| obs.evidence_source == EvidenceSource::LocalDescriptor)
        {
            analyzed = true;
        }

        let relationships = evaluate_for_resolution(&observations);
        for rel in &relationships {
            let r = role(rel);
            let side_unknown = rel.context.sides.as_ref().is_some_and(|sides| {
                sides.is_empty() || (sides.len() == 1 && environment.side.is_none())
            });
            if side_unknown && matches!(r, EdgeRole::Required | EdgeRole::Incompatible) {
                gaps.push(CoverageGap {
                    installed_key: entry.key.clone(),
                    selection: Some(sel.clone()),
                    reason: CoverageGapReason::UncertainRelationship(
                        Problem::UnknownDependencySide,
                    ),
                });
            } else if r == EdgeRole::Uncertain {
                let problem = if rel.kind_status == EvidenceStatus::Contradictory {
                    Problem::ConflictingEvidence
                } else if matches!(rel.kind, RelationKind::Unknown(_)) {
                    Problem::UnknownRelationKind
                } else if rel.identity_reason.as_deref() == Some("ambiguous_title") {
                    Problem::AmbiguousIdentity
                } else {
                    Problem::UnresolvedTarget
                };
                gaps.push(CoverageGap {
                    installed_key: entry.key.clone(),
                    selection: Some(sel.clone()),
                    reason: CoverageGapReason::UncertainRelationship(problem),
                });
            } else if r == EdgeRole::Required
                && rel.target.project.is_none()
                && rel.target.artifact.is_none()
                && !is_runtime_mod_id(rel)
            {
                gaps.push(CoverageGap {
                    installed_key: entry.key.clone(),
                    selection: Some(sel.clone()),
                    reason: CoverageGapReason::UncertainRelationship(Problem::UnresolvedTarget),
                });
            }
        }

        let mut dedup_gaps = Vec::new();
        for gap in gaps {
            if !dedup_gaps.contains(&gap) {
                dedup_gaps.push(gap);
            }
        }

        result.push(InstalledMeta {
            version_number,
            relationships,
            gaps: dedup_gaps,
            analyzed,
        });
    }
    Ok(result)
}

fn is_runtime_mod_id(rel: &AssessedRelationship) -> bool {
    matches!(
        rel.target.declared_mod_id.as_deref(),
        Some("minecraft" | "java" | "fabricloader" | "quilt_loader" | "forge" | "neoforge")
    )
}

fn evidence_provenance(rel: &AssessedRelationship) -> Provenance {
    rel.evidence
        .first()
        .map(|e| Provenance {
            api_version: e.api_version.clone(),
            fetched_at_unix_ms: e.observed_at_unix_ms,
            official_url: None,
            source_metadata: BTreeMap::new(),
        })
        .unwrap_or_default()
}

struct ReverseIndex {
    rev_required: BTreeMap<usize, Vec<(usize, Option<String>, Provenance)>>,
    analyzed_count: usize,
    base_gaps: Vec<CoverageGap>,
}

impl ReverseIndex {
    fn build(
        active_remaining: &BTreeSet<usize>,
        entries: &[InstalledRecord],
        metas: &[InstalledMeta],
        identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    ) -> Self {
        let mut base_gaps = Vec::new();
        let mut analyzed_count = 0usize;
        let mut active_by_identity: BTreeMap<ProjectIdentity, Vec<usize>> = BTreeMap::new();
        let mut active_by_file: BTreeMap<&FileId, usize> = BTreeMap::new();
        let mut active_by_version: BTreeMap<&VersionId, Vec<usize>> = BTreeMap::new();

        for &rem in active_remaining {
            if metas[rem].analyzed {
                analyzed_count += 1;
            }
            base_gaps.extend(metas[rem].gaps.iter().cloned());
            if let Some(sel) = &entries[rem].selection {
                if let Ok(id) = resolve_identity(identities, &sel.project) {
                    active_by_identity.entry(id).or_default().push(rem);
                }
                if let Some(file) = &sel.file {
                    active_by_file.insert(file, rem);
                }
                active_by_version.entry(&sel.version).or_default().push(rem);
            }
        }

        let mut rev_required: BTreeMap<usize, Vec<(usize, Option<String>, Provenance)>> =
            BTreeMap::new();
        for &rem in active_remaining {
            for rel in &metas[rem].relationships {
                if role(rel) != EdgeRole::Required {
                    continue;
                }
                let targets: Vec<usize> = match &rel.target.artifact {
                    Some(Artifact::File(file)) => {
                        active_by_file.get(file).copied().into_iter().collect()
                    }
                    Some(Artifact::Version(ver)) => {
                        active_by_version.get(ver).cloned().unwrap_or_default()
                    }
                    None => match &rel.target.project {
                        Some(project) => match resolve_identity(identities, project) {
                            Ok(id) => active_by_identity.get(&id).cloned().unwrap_or_default(),
                            Err(_) => Vec::new(),
                        },
                        None => Vec::new(),
                    },
                };
                let prov = evidence_provenance(rel);
                for t in targets {
                    if t != rem {
                        rev_required.entry(t).or_default().push((
                            rem,
                            rel.context.version_constraint.clone(),
                            prov.clone(),
                        ));
                    }
                }
            }
        }

        Self {
            rev_required,
            analyzed_count,
            base_gaps,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_reverse_impact(
    target_idx: usize,
    replacement: Option<&ReplacementTarget>,
    active_remaining: &BTreeSet<usize>,
    entries: &[InstalledRecord],
    metas: &[InstalledMeta],
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    loader: &Loader,
    allow_source_alternatives: bool,
) -> ReverseDependencyImpact {
    let index = ReverseIndex::build(active_remaining, entries, metas, identities);
    compute_reverse_impact_with_index(
        target_idx,
        replacement,
        active_remaining,
        &index,
        entries,
        metas,
        identities,
        loader,
        allow_source_alternatives,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_reverse_impact_with_index(
    target_idx: usize,
    replacement: Option<&ReplacementTarget>,
    active_remaining: &BTreeSet<usize>,
    index: &ReverseIndex,
    entries: &[InstalledRecord],
    metas: &[InstalledMeta],
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    loader: &Loader,
    allow_source_alternatives: bool,
    exclude_from_index: Option<usize>,
) -> ReverseDependencyImpact {
    let effective_count = active_remaining.len().saturating_sub(usize::from(
        exclude_from_index.is_some_and(|ex| active_remaining.contains(&ex)),
    ));
    if effective_count == 0 {
        return ReverseDependencyImpact {
            coverage: ReverseDependencyCoverage::Complete,
            dependents: Vec::new(),
            coverage_gaps: Vec::new(),
        };
    }

    let analyzed_count = if let Some(ex) = exclude_from_index
        && active_remaining.contains(&ex)
        && metas[ex].analyzed
    {
        index.analyzed_count.saturating_sub(1)
    } else {
        index.analyzed_count
    };
    let mut coverage_gaps: Vec<CoverageGap> = match exclude_from_index {
        Some(ex) => index
            .base_gaps
            .iter()
            .filter(|g| g.installed_key != entries[ex].key)
            .cloned()
            .collect(),
        None => index.base_gaps.clone(),
    };
    let mut extra_gaps = Vec::new();
    let mut push_extra_gap = |gap: CoverageGap| {
        if !extra_gaps.contains(&gap) {
            extra_gaps.push(gap);
        }
    };

    let mut dependents = Vec::new();
    let mut direct_breaking = Vec::<(usize, Vec<Selection>)>::new();
    let target_entry = &entries[target_idx];

    if let Some(target_sel) = &target_entry.selection {
        let target_id = resolve_identity(identities, &target_sel.project).ok();

        for &rem in active_remaining {
            if exclude_from_index == Some(rem) {
                continue;
            }
            let Some(rem_sel) = &entries[rem].selection else {
                continue;
            };
            for rel in &metas[rem].relationships {
                let r = role(rel);
                if !matches!(
                    r,
                    EdgeRole::Required | EdgeRole::Incompatible | EdgeRole::Advisory
                ) {
                    continue;
                }
                let prov = evidence_provenance(rel);

                match replacement {
                    None => {
                        if r != EdgeRole::Required {
                            continue;
                        }
                        let targets_this = target_matches_selection(
                            identities,
                            &rel.target,
                            target_sel,
                            &target_entry.filename,
                            allow_source_alternatives,
                        );
                        match targets_this {
                            Ok(true) => {
                                let chain = vec![rem_sel.clone(), target_sel.clone()];
                                direct_breaking.push((rem, chain.clone()));
                                dependents.push(DependentImpact {
                                    installed_key: entries[rem].key.clone(),
                                    selection: rem_sel.clone(),
                                    kind: DependentKind::DirectRequired,
                                    chain,
                                    constraint: rel.context.version_constraint.clone(),
                                    provenance: prov,
                                });
                            }
                            Err(problem) => push_extra_gap(CoverageGap {
                                installed_key: entries[rem].key.clone(),
                                selection: Some(rem_sel.clone()),
                                reason: CoverageGapReason::UncertainRelationship(problem),
                            }),
                            Ok(false) => {}
                        }
                    }
                    Some(new_target) => {
                        // Check if this relationship targets either the old or new project identity.
                        let targets_project = match &rel.target.project {
                            Some(project) => match resolve_identity(identities, project) {
                                Ok(id) => Some(id) == target_id,
                                Err(problem) => {
                                    push_extra_gap(CoverageGap {
                                        installed_key: entries[rem].key.clone(),
                                        selection: Some(rem_sel.clone()),
                                        reason: CoverageGapReason::UncertainRelationship(problem),
                                    });
                                    false
                                }
                            },
                            None => match &rel.target.artifact {
                                Some(Artifact::Version(ver)) => {
                                    *ver == target_sel.version
                                        || *ver == new_target.selection.version
                                }
                                Some(Artifact::File(file)) => {
                                    target_sel.file.as_ref() == Some(file)
                                        || new_target.selection.file.as_ref() == Some(file)
                                }
                                None => false,
                            },
                        };
                        if !targets_project {
                            continue;
                        }

                        let verdict = match &rel.context.version_constraint {
                            Some(raw) => {
                                let syntax = constraint_syntax_for(
                                    loader,
                                    raw,
                                    rel.context.constraint_syntax,
                                );
                                crate::dependencies::compatibility::versions::evaluate(
                                    syntax,
                                    raw,
                                    new_target.version_number.as_deref(),
                                )
                            }
                            None => Verdict::Match,
                        };
                        // Explicit incompatibilities always match across confirmed Matching Engine
                        // identities even when automatic cross-source alternatives are disabled.
                        let allow_cross = allow_source_alternatives || r == EdgeRole::Incompatible;
                        let exact_match = match target_matches_selection(
                            identities,
                            &rel.target,
                            &new_target.selection,
                            &new_target.filename,
                            allow_cross,
                        ) {
                            Ok(matched) => matched,
                            Err(problem) => {
                                push_extra_gap(CoverageGap {
                                    installed_key: entries[rem].key.clone(),
                                    selection: Some(rem_sel.clone()),
                                    reason: CoverageGapReason::UncertainRelationship(problem),
                                });
                                continue;
                            }
                        };

                        match r {
                            EdgeRole::Required => {
                                if !exact_match || verdict == Verdict::Mismatch {
                                    let chain = vec![rem_sel.clone(), new_target.selection.clone()];
                                    direct_breaking.push((rem, chain.clone()));
                                    dependents.push(DependentImpact {
                                        installed_key: entries[rem].key.clone(),
                                        selection: rem_sel.clone(),
                                        kind: DependentKind::VersionConstraintMismatch,
                                        chain,
                                        constraint: rel.context.version_constraint.clone(),
                                        provenance: prov,
                                    });
                                } else if matches!(
                                    verdict,
                                    Verdict::Unsupported | Verdict::MissingVersion
                                ) {
                                    push_extra_gap(CoverageGap {
                                        installed_key: entries[rem].key.clone(),
                                        selection: Some(rem_sel.clone()),
                                        reason: CoverageGapReason::UncertainRelationship(
                                            Problem::VersionConstraint {
                                                subject: crate::dependencies::compatibility::Subject::Version(
                                                    new_target.selection.version.clone(),
                                                ),
                                                expected: rel
                                                    .context
                                                    .version_constraint
                                                    .clone()
                                                    .unwrap_or_default(),
                                                actual: new_target.version_number.clone(),
                                                verdict,
                                            },
                                        ),
                                    });
                                }
                            }
                            EdgeRole::Incompatible => {
                                if exact_match && verdict == Verdict::Match {
                                    let chain = vec![rem_sel.clone(), new_target.selection.clone()];
                                    direct_breaking.push((rem, chain.clone()));
                                    dependents.push(DependentImpact {
                                        installed_key: entries[rem].key.clone(),
                                        selection: rem_sel.clone(),
                                        kind: DependentKind::ExplicitIncompatibility,
                                        chain,
                                        constraint: rel.context.version_constraint.clone(),
                                        provenance: prov,
                                    });
                                } else if exact_match
                                    && matches!(
                                        verdict,
                                        Verdict::Unsupported | Verdict::MissingVersion
                                    )
                                {
                                    push_extra_gap(CoverageGap {
                                        installed_key: entries[rem].key.clone(),
                                        selection: Some(rem_sel.clone()),
                                        reason: CoverageGapReason::UncertainRelationship(
                                            Problem::VersionConstraint {
                                                subject: crate::dependencies::compatibility::Subject::Version(
                                                    new_target.selection.version.clone(),
                                                ),
                                                expected: rel
                                                    .context
                                                    .version_constraint
                                                    .clone()
                                                    .unwrap_or_default(),
                                                actual: new_target.version_number.clone(),
                                                verdict,
                                            },
                                        ),
                                    });
                                }
                            }
                            EdgeRole::Advisory
                                if rel.kind == RelationKind::Optional
                                    && exact_match
                                    && verdict == Verdict::Mismatch =>
                            {
                                dependents.push(DependentImpact {
                                    installed_key: entries[rem].key.clone(),
                                    selection: rem_sel.clone(),
                                    kind: DependentKind::OptionalConstraintMismatch,
                                    chain: vec![rem_sel.clone(), new_target.selection.clone()],
                                    constraint: rel.context.version_constraint.clone(),
                                    provenance: prov,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // For replacement, also check explicit incompatibilities declared BY the new target
        // against any remaining installed entry (matching confirmed cross-source identities).
        if let Some(new_target) = replacement {
            for rel in &new_target.relationships {
                if role(rel) != EdgeRole::Incompatible {
                    continue;
                }
                let prov = evidence_provenance(rel);
                for &rem in active_remaining {
                    if exclude_from_index == Some(rem) {
                        continue;
                    }
                    let Some(rem_sel) = &entries[rem].selection else {
                        continue;
                    };
                    let matched = match target_matches_selection(
                        identities,
                        &rel.target,
                        rem_sel,
                        &entries[rem].filename,
                        true,
                    ) {
                        Ok(matched) => matched,
                        Err(problem) => {
                            push_extra_gap(CoverageGap {
                                installed_key: entries[rem].key.clone(),
                                selection: Some(rem_sel.clone()),
                                reason: CoverageGapReason::UncertainRelationship(problem),
                            });
                            false
                        }
                    };
                    if matched {
                        let verdict = match &rel.context.version_constraint {
                            Some(raw) => {
                                let syntax = constraint_syntax_for(
                                    loader,
                                    raw,
                                    rel.context.constraint_syntax,
                                );
                                crate::dependencies::compatibility::versions::evaluate(
                                    syntax,
                                    raw,
                                    metas[rem].version_number.as_deref(),
                                )
                            }
                            None => Verdict::Match,
                        };
                        if verdict == Verdict::Match {
                            let chain = vec![new_target.selection.clone(), rem_sel.clone()];
                            direct_breaking.push((rem, chain.clone()));
                            dependents.push(DependentImpact {
                                installed_key: entries[rem].key.clone(),
                                selection: rem_sel.clone(),
                                kind: DependentKind::ExplicitIncompatibility,
                                chain,
                                constraint: rel.context.version_constraint.clone(),
                                provenance: prov.clone(),
                            });
                        } else if matches!(verdict, Verdict::Unsupported | Verdict::MissingVersion)
                        {
                            push_extra_gap(CoverageGap {
                                installed_key: entries[rem].key.clone(),
                                selection: Some(rem_sel.clone()),
                                reason: CoverageGapReason::UncertainRelationship(
                                    Problem::VersionConstraint {
                                        subject:
                                            crate::dependencies::compatibility::Subject::Version(
                                                rem_sel.version.clone(),
                                            ),
                                        expected: rel
                                            .context
                                            .version_constraint
                                            .clone()
                                            .unwrap_or_default(),
                                        actual: metas[rem].version_number.clone(),
                                        verdict,
                                    },
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    // BFS backwards from direct_breaking to collect transitive required dependents.
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for (rem, chain) in direct_breaking {
        if visited.insert(rem) {
            queue.push_back((rem, chain));
        }
    }
    while let Some((current, suffix_chain)) = queue.pop_front() {
        if let Some(parents) = index.rev_required.get(&current) {
            for (parent_idx, constraint, prov) in parents {
                if exclude_from_index == Some(*parent_idx) || !visited.insert(*parent_idx) {
                    continue;
                }
                let Some(parent_sel) = &entries[*parent_idx].selection else {
                    continue;
                };
                let mut chain = Vec::with_capacity(suffix_chain.len() + 1);
                chain.push(parent_sel.clone());
                chain.extend(suffix_chain.iter().cloned());
                dependents.push(DependentImpact {
                    installed_key: entries[*parent_idx].key.clone(),
                    selection: parent_sel.clone(),
                    kind: DependentKind::TransitiveRequired,
                    chain: chain.clone(),
                    constraint: constraint.clone(),
                    provenance: prov.clone(),
                });
                queue.push_back((*parent_idx, chain));
            }
        }
    }

    for gap in extra_gaps {
        if !coverage_gaps.contains(&gap) {
            coverage_gaps.push(gap);
        }
    }

    let coverage = if coverage_gaps.is_empty() {
        ReverseDependencyCoverage::Complete
    } else if analyzed_count > 0 {
        ReverseDependencyCoverage::Partial
    } else {
        ReverseDependencyCoverage::Unavailable
    };

    dependents.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.installed_key.cmp(&b.installed_key))
            .then_with(|| a.selection.cmp(&b.selection))
    });

    ReverseDependencyImpact {
        coverage,
        dependents,
        coverage_gaps,
    }
}

async fn load_replacement_target(
    selection: &Selection,
    request: &ResolveRequest<'_>,
    environment: &Environment,
    policy: &InstallationPolicy,
    metadata: &mut Metadata<'_>,
) -> Result<Option<ReplacementTarget>, SourceError> {
    if !policy.permits(selection.project.0.source()) {
        return Ok(None);
    }
    let details = match metadata.details(&selection.version).await {
        Ok(details) => details,
        Err(Problem::Provider(SourceError::Cancelled)) => return Err(SourceError::Cancelled),
        Err(_) => return Ok(None),
    };
    if details.version.project != selection.project || policy.check(&details.version).is_err() {
        return Ok(None);
    }
    let file = match &selection.file {
        Some(id) => details.files.iter().find(|f| f.id == *id),
        None => {
            if details.files.len() == 1 {
                details.files.first()
            } else {
                let mut primary = details.files.iter().filter(|f| f.primary == Some(true));
                match (primary.next(), primary.next()) {
                    (Some(f), None) => Some(f),
                    _ => None,
                }
            }
        }
    };
    let Some(file) = file else {
        return Ok(None);
    };
    let mut observations = Vec::new();
    for decl in &details.dependencies {
        if let Ok(obs) = DependencyObservation::from_provider(
            &selection.project,
            &selection.version,
            decl.clone(),
        ) {
            observations.push(obs);
        }
    }
    for obs in request.observations {
        if obs.origin.project == selection.project {
            if observations.len() == MAX_OBSERVATIONS_PER_NODE {
                break;
            }
            observations.push(obs.clone());
        }
    }
    observations.retain(|obs| {
        let in_scope = match &obs.origin.artifact {
            None => true,
            Some(Artifact::Version(ver)) => ver == &selection.version,
            Some(Artifact::File(f)) => f == &file.id,
        };
        in_scope
            && applies(&obs.context, request)
            && obs.context.sides.as_ref().is_none_or(|sides| {
                sides.is_empty() || environment.side.is_none_or(|side| sides.contains(&side))
            })
    });
    let relationships = evaluate_for_resolution(&observations);
    Ok(Some(ReplacementTarget {
        selection: Selection {
            project: selection.project.clone(),
            version: selection.version.clone(),
            file: Some(file.id.clone()),
        },
        version_number: details.version.version_number.clone(),
        filename: file.filename.clone(),
        relationships,
    }))
}

fn classify_replacement(
    entry: &InstalledRecord,
    installed_ver: Option<&str>,
    target: &ReplacementTarget,
    loader: &Loader,
    base_reason: ReplaceReason,
) -> (ProposedAction, VersionOrder, ReplaceReason, bool) {
    let installed_sel = entry
        .selection
        .as_ref()
        .expect("replacement requires known installed selection");
    let source_switched = installed_sel.project.0.source() != target.selection.project.0.source();
    let order = compare_versions(loader, installed_ver, target.version_number.as_deref());
    let (proposed, reason) = if source_switched {
        (
            ProposedAction::Replace {
                reason: ReplaceReason::SourceSwitch,
                order,
            },
            ReplaceReason::SourceSwitch,
        )
    } else if installed_sel.version == target.selection.version {
        (
            ProposedAction::Replace {
                reason: ReplaceReason::FileChanged,
                order: VersionOrder::Same,
            },
            ReplaceReason::FileChanged,
        )
    } else {
        match order {
            VersionOrder::Upgrade => (ProposedAction::Upgrade { order }, base_reason),
            VersionOrder::Downgrade => (ProposedAction::Downgrade { order }, base_reason),
            VersionOrder::Same => (
                ProposedAction::Replace {
                    reason: ReplaceReason::FileChanged,
                    order,
                },
                ReplaceReason::FileChanged,
            ),
            VersionOrder::Indeterminate(_) => (
                ProposedAction::Replace {
                    reason: ReplaceReason::IndeterminateOrder,
                    order,
                },
                ReplaceReason::IndeterminateOrder,
            ),
        }
    };
    (proposed, order, reason, source_switched)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_replacement_confirmation(
    entry: &InstalledRecord,
    proposed: &ProposedAction,
    order: VersionOrder,
    source_switched: bool,
    target: &ReplacementTarget,
    reverse_impact: &ReverseDependencyImpact,
    freshness: &FreshnessSnapshot,
    candidate_confirmations: &mut BTreeMap<ActionFingerprint, ActionConfirmation>,
) -> (Option<ConfirmationRequirement>, bool) {
    let installed_sel = entry
        .selection
        .as_ref()
        .expect("replacement requires known installed selection");
    let version_changed = installed_sel.version != target.selection.version;
    let file_changed = installed_sel.file != target.selection.file;
    let mut reasons = protection_reasons(entry, false, version_changed, file_changed);
    if source_switched {
        reasons.insert(ConfirmationReason::SourceSwitch);
    }
    if matches!(order, VersionOrder::Indeterminate(_)) {
        reasons.insert(ConfirmationReason::IndeterminateVersionOrder);
    }
    if !reverse_impact.has_breaking_dependents()
        && reverse_impact.coverage != ReverseDependencyCoverage::Complete
    {
        reasons.insert(ConfirmationReason::IncompleteReverseDependencies);
    }
    if reasons.is_empty() {
        return (None, false);
    }
    let reasons_vec: Vec<ConfirmationReason> = reasons.into_iter().collect();
    let installed_ref = InstalledArtifactRef::from(entry);
    let action_fp = compute_action_fingerprint(
        proposed,
        Some(&installed_ref),
        Some(&target.selection),
        Some(&target.filename),
        target.version_number.as_deref(),
        &reasons_vec,
    );
    let token = ConfirmationToken {
        revision: freshness.revision,
        profile_revision: freshness.profile_revision,
        snapshot_fingerprint: freshness.snapshot_fingerprint.clone(),
        action_fingerprint: action_fp.clone(),
    };
    let confirmed = candidate_confirmations.remove(&action_fp).is_some();
    (
        Some(ConfirmationRequirement {
            token,
            reasons: reasons_vec,
        }),
        confirmed,
    )
}

fn find_implicated_installed(
    graph: &DependencyGraph,
    compatibility: &GraphAssessment,
    kept_installed_indices: &BTreeSet<usize>,
    entries: &[InstalledRecord],
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
) -> BTreeSet<usize> {
    let mut by_file = BTreeMap::new();
    let mut by_version: BTreeMap<&VersionId, Vec<usize>> = BTreeMap::new();
    let mut by_identity: BTreeMap<ProjectIdentity, Vec<usize>> = BTreeMap::new();
    for &idx in kept_installed_indices {
        if let Some(sel) = &entries[idx].selection {
            if let Some(file) = &sel.file {
                by_file.insert(file, idx);
            }
            by_version.entry(&sel.version).or_default().push(idx);
            if let Ok(id) = resolve_identity(identities, &sel.project) {
                by_identity.entry(id).or_default().push(idx);
            }
        }
    }

    let mut implicated = BTreeSet::new();
    let mark_node = |implicated: &mut BTreeSet<usize>, node_id: NodeId| {
        if let Some(node) = graph.nodes.get(node_id)
            && let Some(&idx) = by_file.get(&node.file)
        {
            implicated.insert(idx);
        }
    };

    for finding in &compatibility.findings {
        let issue = &finding.issue;
        if let Some(node_id) = issue.node {
            mark_node(&mut implicated, node_id);
        }
        match &issue.problem {
            Problem::PinnedConflict { selection } => {
                if let Some(file) = &selection.file {
                    if let Some(&idx) = by_file.get(file) {
                        implicated.insert(idx);
                    }
                } else if let Ok(id) = resolve_identity(identities, &selection.project)
                    && let Some(list) = by_identity.get(&id)
                {
                    implicated.extend(list.iter().copied());
                }
            }
            Problem::VersionConflict { nodes, .. } | Problem::DuplicateModId { nodes, .. } => {
                for &node_id in nodes {
                    mark_node(&mut implicated, node_id);
                }
            }
            Problem::Incompatible { target } => {
                mark_node(&mut implicated, *target);
            }
            Problem::VersionConstraint { subject, .. } => {
                if let crate::dependencies::compatibility::Subject::Version(ver) = subject {
                    if let Some(list) = by_version.get(ver) {
                        implicated.extend(list.iter().copied());
                    }
                } else if let crate::dependencies::compatibility::Subject::File(file) = subject
                    && let Some(&idx) = by_file.get(file)
                {
                    implicated.insert(idx);
                }
            }
            _ => {}
        }
        if let Some(edge_id) = issue.edge
            && let Some(edge) = graph.edges.get(edge_id)
        {
            if let Some(to) = edge.to {
                mark_node(&mut implicated, to);
            } else if let Some(project) = &edge.relationship.target.project
                && let Ok(id) = resolve_identity(identities, project)
                && let Some(list) = by_identity.get(&id)
            {
                implicated.extend(list.iter().copied());
            }
        }
    }

    implicated
}

fn find_unique_node_for_identity<'a>(
    graph: &'a DependencyGraph,
    identity: &ProjectIdentity,
) -> Option<(NodeId, &'a Node)> {
    let mut matches = graph
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.identity == *identity);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

#[allow(clippy::too_many_arguments)]
async fn solve_active(
    resolver: &Resolver<'_>,
    request: &ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    environment: &Environment,
    policy_context: PolicyContext<'_>,
    roots: &[Selection],
    installed_sels: &[Selection],
    metadata: &mut Metadata<'_>,
    max_passes: usize,
) -> Result<Resolution, SourceError> {
    if roots.is_empty() {
        return Ok(Resolution {
            revision: request.revision,
            game_version: request.game_version.clone(),
            loader: request.loader.clone(),
            graph: DependencyGraph::default(),
            stats: metadata.stats.clone(),
            compatibility: Some(GraphAssessment {
                state: State::CompatibleMetadata,
                nodes: BTreeMap::new(),
                findings: Vec::new(),
            }),
        });
    }
    let effective_inputs = Inputs {
        loader_version: inputs.loader_version.clone(),
        java_version: inputs.java_version.clone(),
        side: inputs.side,
        installed: installed_sels,
        metadata: inputs.metadata.clone(),
    };
    let effective_request = ResolveRequest {
        roots,
        ..request.clone()
    };
    resolver
        .solve(
            &effective_request,
            Some((&effective_inputs, environment)),
            metadata,
            Some(policy_context),
            max_passes,
        )
        .await
}

#[allow(clippy::too_many_lines)]
pub(super) async fn execute_reconciliation(
    resolver: &Resolver<'_>,
    request: ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    reconciliation: &ReconciliationRequest<'_>,
    snapshot_integrity: SnapshotIntegrity,
    snapshot_state_digest: Option<&str>,
    cancel: CancellationToken,
) -> Result<InstallPlan, SourceError> {
    if request.memberships.len() > MAX_MEMBERSHIPS
        || request.observations.len() > MAX_EXTRA_OBSERVATIONS
        || reconciliation.relationship_choices.len() > 64
        || reconciliation.confirmations.len() > MAX_CONFIRMATIONS
        || !bounded_inputs(inputs)
    {
        return Err(SourceError::InvalidRequest);
    }

    let entries = normalize_entries(
        reconciliation.snapshot,
        inputs.installed,
        resolver.limits.nodes,
    )?;
    if (request.roots.is_empty() && entries.is_empty() && snapshot_state_digest.is_none())
        || request.roots.len().saturating_add(entries.len()) > resolver.limits.nodes
        || reconciliation.removals.len() > resolver.limits.nodes
    {
        return Err(SourceError::InvalidRequest);
    }

    // Resolve removal requests against normalized entries.
    let mut entry_by_key = BTreeMap::new();
    let mut entry_by_file = BTreeMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        entry_by_key.insert(entry.key.as_str(), idx);
        if let Some(file) = entry.selection.as_ref().and_then(|s| s.file.as_ref()) {
            entry_by_file.insert(file, idx);
        }
    }

    let mut requested_removals = BTreeSet::new();
    for removal in reconciliation.removals {
        let matched = match removal {
            RemovalRequest::ByKey(key) => entry_by_key.get(key.as_str()).copied(),
            RemovalRequest::ByFile(file) => entry_by_file.get(file).copied(),
        };
        let Some(idx) = matched else {
            return Err(SourceError::InvalidRequest);
        };
        requested_removals.insert(idx);
    }

    let environment = Environment {
        game_version: request.game_version.clone(),
        loader: request.loader.clone(),
        loader_version: inputs.loader_version.clone(),
        java_version: inputs.java_version.clone(),
        side: inputs.side,
    };

    let freshness = build_freshness_snapshot(
        &request,
        &environment,
        &inputs.metadata,
        reconciliation.policy,
        reconciliation.relationship_choices,
        reconciliation.snapshot.profile_revision,
        &entries,
        reconciliation.removals,
        snapshot_state_digest,
    );

    // Partition confirmations into stale vs active-snapshot candidates.
    let mut rejected_confirmations = Vec::new();
    let mut candidate_confirmations = BTreeMap::new();
    let sorted_confirmations: BTreeSet<&ActionConfirmation> =
        reconciliation.confirmations.iter().collect();
    for confirmation in sorted_confirmations {
        let token = &confirmation.token;
        if token.revision != freshness.revision
            || token.profile_revision != freshness.profile_revision
        {
            rejected_confirmations.push(RejectedConfirmation {
                token: token.clone(),
                reason: ConfirmationRejection::StaleRevision,
            });
        } else if token.snapshot_fingerprint != freshness.snapshot_fingerprint {
            rejected_confirmations.push(RejectedConfirmation {
                token: token.clone(),
                reason: ConfirmationRejection::StaleSnapshot,
            });
        } else {
            candidate_confirmations.insert(token.action_fingerprint.clone(), confirmation.clone());
        }
    }

    let identities = matching_identities(request.memberships);

    // Map known installed entries by verified ProjectIdentity.
    let mut installed_by_identity: BTreeMap<ProjectIdentity, Vec<usize>> = BTreeMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        if let Some(sel) = &entry.selection
            && let Ok(id) = resolve_identity(&identities, &sel.project)
        {
            installed_by_identity.entry(id).or_default().push(idx);
        }
    }

    // Match user roots against installed entries by verified ProjectIdentity ONLY.
    let unique_roots: Vec<Selection> = request
        .roots
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut explicit_replacements: BTreeMap<usize, Selection> = BTreeMap::new();
    let mut explicit_keeps: BTreeSet<usize> = BTreeSet::new();
    let mut new_user_roots: Vec<Selection> = Vec::new();
    for root in &unique_roots {
        let matched = resolve_identity(&identities, &root.project)
            .ok()
            .and_then(|id| installed_by_identity.get(&id))
            .filter(|list| list.len() == 1)
            .map(|list| list[0]);
        if let Some(idx) = matched {
            if requested_removals.contains(&idx) {
                return Err(SourceError::InvalidRequest);
            }
            let installed_sel = entries[idx]
                .selection
                .as_ref()
                .expect("matched entry has selection");
            let same_installed = root.project == installed_sel.project
                && root.version == installed_sel.version
                && (root.file.is_none() || root.file == installed_sel.file);
            if same_installed {
                explicit_keeps.insert(idx);
            } else {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    explicit_replacements.entry(idx)
                {
                    entry.insert(root.clone());
                } else {
                    // Two conflicting user roots for the same installed project -> pass both to solver to report conflict.
                    new_user_roots.push(root.clone());
                }
            }
        } else {
            new_user_roots.push(root.clone());
        }
    }

    with_cancellation(&cancel, async {
        let _slot = resolver
            .operations
            .acquire()
            .await
            .expect("resolver owns semaphore");
        let mut metadata = Metadata::new(
            &resolver.providers,
            resolver.limits,
            cancel.child_token(),
            true,
        );

        let installed_metas = collect_installed_meta(
            &entries,
            &request,
            &environment,
            reconciliation.policy,
            &mut metadata,
        )
        .await?;

        // 1. Evaluate requested removals to a fixed point so unapproved/conflicting
        // removals remain in the active set and affect reverse-dependency checks for
        // sibling removals in the same batch.
        let mut unapproved_removals = BTreeSet::new();
        let mut removal_outcomes = BTreeMap::<usize, RemovalOutcome>::new();
        let mut removal_consumed_fps = Vec::<ActionFingerprint>::new();
        if !requested_removals.is_empty() {
            loop {
                let active_rem: BTreeSet<usize> = (0..entries.len())
                    .filter(|idx| {
                        !requested_removals.contains(idx) || unapproved_removals.contains(idx)
                    })
                    .collect();
                let rev_index =
                    ReverseIndex::build(&active_rem, &entries, &installed_metas, &identities);
                let mut next_outcomes = BTreeMap::<usize, RemovalOutcome>::new();
                let mut next_consumed = Vec::<ActionFingerprint>::new();
                let mut grew = false;
                for &idx in &requested_removals {
                    let entry = &entries[idx];
                    let reverse_impact = compute_reverse_impact_with_index(
                        idx,
                        None,
                        &active_rem,
                        &rev_index,
                        &entries,
                        &installed_metas,
                        &identities,
                        &request.loader,
                        reconciliation.policy.allow_source_alternatives,
                        Some(idx),
                    );
                    let conflict = reverse_impact.has_breaking_dependents();
                    let mut reasons = protection_reasons(entry, true, true, true);
                    if !conflict && reverse_impact.coverage != ReverseDependencyCoverage::Complete {
                        reasons.insert(ConfirmationReason::IncompleteReverseDependencies);
                    }
                    let (confirmation, confirmed) = if conflict || reasons.is_empty() {
                        (None, false)
                    } else {
                        let reasons_vec: Vec<ConfirmationReason> = reasons.into_iter().collect();
                        let proposed = ProposedAction::Remove {
                            reason: RemoveReason::UserRequested,
                        };
                        let installed_ref = InstalledArtifactRef::from(entry);
                        let action_fp = compute_action_fingerprint(
                            &proposed,
                            Some(&installed_ref),
                            None,
                            None,
                            None,
                            &reasons_vec,
                        );
                        let token = ConfirmationToken {
                            revision: freshness.revision,
                            profile_revision: freshness.profile_revision,
                            snapshot_fingerprint: freshness.snapshot_fingerprint.clone(),
                            action_fingerprint: action_fp.clone(),
                        };
                        let ok = candidate_confirmations.contains_key(&action_fp);
                        if ok {
                            next_consumed.push(action_fp);
                        }
                        (
                            Some(ConfirmationRequirement {
                                token,
                                reasons: reasons_vec,
                            }),
                            ok,
                        )
                    };
                    let approved = !conflict && (confirmation.is_none() || confirmed);
                    if !approved && unapproved_removals.insert(idx) {
                        grew = true;
                    }
                    next_outcomes.insert(
                        idx,
                        RemovalOutcome {
                            reverse_impact,
                            confirmation,
                            confirmed,
                            conflict,
                        },
                    );
                }
                removal_outcomes = next_outcomes;
                removal_consumed_fps = next_consumed;
                if !grew {
                    break;
                }
            }
        }
        for fp in removal_consumed_fps {
            candidate_confirmations.remove(&fp);
        }
        let approved_removals: BTreeSet<usize> = requested_removals
            .iter()
            .copied()
            .filter(|idx| !unapproved_removals.contains(idx))
            .collect();

        // Active remaining installed entries after accounting for approved vs blocked removals.
        let active_after_removals: BTreeSet<usize> = (0..entries.len())
            .filter(|idx| !approved_removals.contains(idx))
            .collect();

        // 2. Evaluate explicit user-requested replacements.
        let mut replacement_outcomes = BTreeMap::<usize, ReplacementOutcome>::new();
        let mut approved_replacements = BTreeMap::<usize, Selection>::new();
        let mut unresolved_explicit_roots = Vec::<Selection>::new();
        for (&idx, target_root) in &explicit_replacements {
            let entry = &entries[idx];
            let Some(target) = load_replacement_target(
                target_root,
                &request,
                &environment,
                reconciliation.policy,
                &mut metadata,
            )
            .await?
            else {
                unresolved_explicit_roots.push(target_root.clone());
                continue;
            };
            let others: BTreeSet<usize> = active_after_removals
                .iter()
                .copied()
                .filter(|&other| other != idx)
                .collect();
            let reverse_impact = compute_reverse_impact(
                idx,
                Some(&target),
                &others,
                &entries,
                &installed_metas,
                &identities,
                &request.loader,
                reconciliation.policy.allow_source_alternatives,
            );
            let (proposed, order, reason, source_switched) = classify_replacement(
                entry,
                installed_metas[idx].version_number.as_deref(),
                &target,
                &request.loader,
                ReplaceReason::UserSelection,
            );
            let conflict = reverse_impact.has_breaking_dependents();
            let (confirmation, confirmed) = if conflict {
                (None, false)
            } else {
                evaluate_replacement_confirmation(
                    entry,
                    &proposed,
                    order,
                    source_switched,
                    &target,
                    &reverse_impact,
                    &freshness,
                    &mut candidate_confirmations,
                )
            };
            if !conflict && (confirmation.is_none() || confirmed) {
                approved_replacements.insert(idx, target.selection.clone());
            }
            replacement_outcomes.insert(
                idx,
                ReplacementOutcome {
                    proposed,
                    order,
                    reason,
                    target: target.selection,
                    target_version_number: target.version_number,
                    reverse_impact,
                    confirmation,
                    confirmed,
                    conflict,
                },
            );
        }

        // 3. Build active roots for unified resolution.
        let mut kept_installed_indices: BTreeSet<usize> = active_after_removals
            .iter()
            .copied()
            .filter(|idx| !approved_replacements.contains_key(idx))
            .collect();

        // If policy requests replacing compatible installed files, unpin unprotected managed
        // non-explicit entries that aren't explicitly selected by the user so the solver can upgrade them.
        let mut policy_relaxed = BTreeSet::new();
        if reconciliation.policy.replace_compatible_installed {
            for &idx in &kept_installed_indices {
                let entry = &entries[idx];
                if is_unprotected_managed(entry)
                    && !explicit_keeps.contains(&idx)
                    && !removal_outcomes.contains_key(&idx)
                    && entry.selection.is_some()
                    && entry
                        .selection
                        .as_ref()
                        .is_some_and(|s| reconciliation.policy.permits(s.project.0.source()))
                {
                    policy_relaxed.insert(idx);
                }
            }
        }

        let build_solve_roots = |kept: &BTreeSet<usize>,
                                 relaxed: &BTreeSet<usize>,
                                 replacements: &BTreeMap<usize, Selection>|
         -> (Vec<Selection>, Vec<Selection>) {
            let mut roots = Vec::new();
            let mut installed_sels = Vec::new();
            roots.extend(new_user_roots.iter().cloned());
            roots.extend(unresolved_explicit_roots.iter().cloned());
            for sel in replacements.values() {
                roots.push(sel.clone());
            }
            for &idx in kept {
                if relaxed.contains(&idx) {
                    continue;
                }
                if let Some(sel) = &entries[idx].selection
                    && reconciliation.policy.permits(sel.project.0.source())
                {
                    roots.push(sel.clone());
                    installed_sels.push(sel.clone());
                }
            }
            (roots, installed_sels)
        };

        let policy_context = PolicyContext {
            settings: reconciliation.policy,
            choices: reconciliation.relationship_choices,
            forced: None,
        };

        let (initial_roots, initial_installed) = build_solve_roots(
            &kept_installed_indices,
            &policy_relaxed,
            &approved_replacements,
        );
        let mut resolution = solve_active(
            resolver,
            &request,
            inputs,
            &environment,
            policy_context,
            &initial_roots,
            &initial_installed,
            &mut metadata,
            resolver.limits.passes,
        )
        .await?;

        // Check if policy_relaxed entries actually got resolved in the new graph; if any weren't
        // pulled in by dependencies, keep them as installed!
        if !policy_relaxed.is_empty() {
            let mut missing_policy = BTreeSet::new();
            for &idx in &policy_relaxed {
                let Some(sel) = &entries[idx].selection else {
                    continue;
                };
                let Ok(id) = resolve_identity(&identities, &sel.project) else {
                    missing_policy.insert(idx);
                    continue;
                };
                if let Some((_, node)) = find_unique_node_for_identity(&resolution.graph, &id) {
                    if sel.file.as_ref() != Some(&node.file) {
                        let target_sel = selection_for(node);
                        if let Some(target) = load_replacement_target(
                            &target_sel,
                            &request,
                            &environment,
                            reconciliation.policy,
                            &mut metadata,
                        )
                        .await?
                        {
                            let others: BTreeSet<usize> = active_after_removals
                                .iter()
                                .copied()
                                .filter(|&other| other != idx)
                                .collect();
                            let reverse_impact = compute_reverse_impact(
                                idx,
                                Some(&target),
                                &others,
                                &entries,
                                &installed_metas,
                                &identities,
                                &request.loader,
                                reconciliation.policy.allow_source_alternatives,
                            );
                            let (proposed, order, reason, source_switched) = classify_replacement(
                                &entries[idx],
                                installed_metas[idx].version_number.as_deref(),
                                &target,
                                &request.loader,
                                ReplaceReason::PolicyReplacement,
                            );
                            let conflict = reverse_impact.has_breaking_dependents();
                            let (confirmation, confirmed) = if conflict {
                                (None, false)
                            } else {
                                evaluate_replacement_confirmation(
                                    &entries[idx],
                                    &proposed,
                                    order,
                                    source_switched,
                                    &target,
                                    &reverse_impact,
                                    &freshness,
                                    &mut candidate_confirmations,
                                )
                            };
                            if !conflict && (confirmation.is_none() || confirmed) {
                                approved_replacements.insert(idx, target.selection.clone());
                                kept_installed_indices.remove(&idx);
                            } else {
                                missing_policy.insert(idx);
                            }
                            replacement_outcomes.insert(
                                idx,
                                ReplacementOutcome {
                                    proposed,
                                    order,
                                    reason,
                                    target: target.selection,
                                    target_version_number: target.version_number,
                                    reverse_impact,
                                    confirmation,
                                    confirmed,
                                    conflict,
                                },
                            );
                        }
                    }
                } else {
                    missing_policy.insert(idx);
                }
            }
            if !missing_policy.is_empty() {
                for idx in missing_policy {
                    policy_relaxed.remove(&idx);
                }
                let (roots, inst) = build_solve_roots(
                    &kept_installed_indices,
                    &policy_relaxed,
                    &approved_replacements,
                );
                resolution = solve_active(
                    resolver,
                    &request,
                    inputs,
                    &environment,
                    policy_context,
                    &roots,
                    &inst,
                    &mut metadata,
                    resolver.limits.passes,
                )
                .await?;
            }
        }

        // 4. Handle dependency-driven conflicts with installed files.
        let compat = resolution
            .compatibility
            .as_ref()
            .expect("reconciliation supplies assessment");
        let implicated = find_implicated_installed(
            &resolution.graph,
            compat,
            &kept_installed_indices,
            &entries,
            &identities,
        );
        let relaxable_unprotected: BTreeSet<usize> = implicated
            .iter()
            .copied()
            .filter(|&idx| {
                !explicit_keeps.contains(&idx)
                    && !replacement_outcomes.contains_key(&idx)
                    && !removal_outcomes.contains_key(&idx)
                    && is_unprotected_managed(&entries[idx])
            })
            .collect();

        if !relaxable_unprotected.is_empty() && Instant::now() < metadata.deadline {
            let (relaxed_roots, relaxed_inst) = build_solve_roots(
                &kept_installed_indices,
                &relaxable_unprotected,
                &approved_replacements,
            );
            let relaxed = solve_active(
                resolver,
                &request,
                inputs,
                &environment,
                policy_context,
                &relaxed_roots,
                &relaxed_inst,
                &mut metadata,
                resolver.limits.passes,
            )
            .await?;
            let mut accepted_any = false;
            let mut revert_to_baseline = false;
            for &idx in &relaxable_unprotected {
                let Some(sel) = &entries[idx].selection else {
                    continue;
                };
                let Ok(id) = resolve_identity(&identities, &sel.project) else {
                    continue;
                };
                let Some((_, node)) = find_unique_node_for_identity(&relaxed.graph, &id) else {
                    revert_to_baseline = true;
                    continue;
                };
                if sel.file.as_ref() == Some(&node.file) {
                    continue;
                }
                let target_sel = selection_for(node);
                let Some(target) = load_replacement_target(
                    &target_sel,
                    &request,
                    &environment,
                    reconciliation.policy,
                    &mut metadata,
                )
                .await?
                else {
                    revert_to_baseline = true;
                    continue;
                };
                let others: BTreeSet<usize> = kept_installed_indices
                    .iter()
                    .copied()
                    .filter(|&other| other != idx)
                    .collect();
                let reverse_impact = compute_reverse_impact(
                    idx,
                    Some(&target),
                    &others,
                    &entries,
                    &installed_metas,
                    &identities,
                    &request.loader,
                    reconciliation.policy.allow_source_alternatives,
                );
                let (proposed, order, reason, source_switched) = classify_replacement(
                    &entries[idx],
                    installed_metas[idx].version_number.as_deref(),
                    &target,
                    &request.loader,
                    ReplaceReason::DependencyConflict,
                );
                let conflict = reverse_impact.has_breaking_dependents();
                let (confirmation, confirmed) = if conflict {
                    (None, false)
                } else {
                    evaluate_replacement_confirmation(
                        &entries[idx],
                        &proposed,
                        order,
                        source_switched,
                        &target,
                        &reverse_impact,
                        &freshness,
                        &mut candidate_confirmations,
                    )
                };
                if !conflict && (confirmation.is_none() || confirmed) {
                    accepted_any = true;
                    approved_replacements.insert(idx, target.selection.clone());
                    kept_installed_indices.remove(&idx);
                } else {
                    revert_to_baseline = true;
                }
                replacement_outcomes.insert(
                    idx,
                    ReplacementOutcome {
                        proposed,
                        order,
                        reason,
                        target: target.selection,
                        target_version_number: target.version_number,
                        reverse_impact,
                        confirmation,
                        confirmed,
                        conflict,
                    },
                );
            }
            if accepted_any && !revert_to_baseline {
                resolution = relaxed;
            } else if accepted_any {
                let (roots, inst) = build_solve_roots(
                    &kept_installed_indices,
                    &BTreeSet::new(),
                    &approved_replacements,
                );
                resolution = solve_active(
                    resolver,
                    &request,
                    inputs,
                    &environment,
                    policy_context,
                    &roots,
                    &inst,
                    &mut metadata,
                    resolver.limits.passes,
                )
                .await?;
            }
        }

        // 5. Probe protected implicated installed files so we can issue exact ConfirmationTokens
        // (and accept if the caller already confirmed that exact replacement!).
        let compat_now = resolution
            .compatibility
            .as_ref()
            .expect("reconciliation supplies assessment");
        let protected_implicated: Vec<usize> = find_implicated_installed(
            &resolution.graph,
            compat_now,
            &kept_installed_indices,
            &entries,
            &identities,
        )
        .into_iter()
        .filter(|&idx| {
            !replacement_outcomes.contains_key(&idx)
                && !removal_outcomes.contains_key(&idx)
                && !is_unprotected_managed(&entries[idx])
        })
        .take(MAX_PROTECTED_PROBES)
        .collect();

        let mut confirmed_protected = false;
        for idx in protected_implicated {
            if Instant::now() >= metadata.deadline {
                break;
            }
            let Some(sel) = &entries[idx].selection else {
                continue;
            };
            let Ok(id) = resolve_identity(&identities, &sel.project) else {
                continue;
            };
            let probe_relax: BTreeSet<usize> = [idx].into_iter().collect();
            let (probe_roots, probe_inst) = build_solve_roots(
                &kept_installed_indices,
                &probe_relax,
                &approved_replacements,
            );
            let probe = solve_active(
                resolver,
                &request,
                inputs,
                &environment,
                policy_context,
                &probe_roots,
                &probe_inst,
                &mut metadata,
                resolver.limits.passes.min(2),
            )
            .await?;
            let Some((_, node)) = find_unique_node_for_identity(&probe.graph, &id) else {
                continue;
            };
            if sel.file.as_ref() == Some(&node.file) {
                continue;
            }
            let target_sel = selection_for(node);
            let Some(target) = load_replacement_target(
                &target_sel,
                &request,
                &environment,
                reconciliation.policy,
                &mut metadata,
            )
            .await?
            else {
                continue;
            };
            let others: BTreeSet<usize> = kept_installed_indices
                .iter()
                .copied()
                .filter(|&other| other != idx)
                .collect();
            let reverse_impact = compute_reverse_impact(
                idx,
                Some(&target),
                &others,
                &entries,
                &installed_metas,
                &identities,
                &request.loader,
                reconciliation.policy.allow_source_alternatives,
            );
            let (proposed, order, reason, source_switched) = classify_replacement(
                &entries[idx],
                installed_metas[idx].version_number.as_deref(),
                &target,
                &request.loader,
                ReplaceReason::DependencyConflict,
            );
            let conflict = reverse_impact.has_breaking_dependents();
            let (confirmation, confirmed) = if conflict {
                (None, false)
            } else {
                evaluate_replacement_confirmation(
                    &entries[idx],
                    &proposed,
                    order,
                    source_switched,
                    &target,
                    &reverse_impact,
                    &freshness,
                    &mut candidate_confirmations,
                )
            };
            if !conflict && confirmed {
                confirmed_protected = true;
                approved_replacements.insert(idx, target.selection.clone());
                kept_installed_indices.remove(&idx);
            }
            replacement_outcomes.insert(
                idx,
                ReplacementOutcome {
                    proposed,
                    order,
                    reason,
                    target: target.selection,
                    target_version_number: target.version_number,
                    reverse_impact,
                    confirmation,
                    confirmed,
                    conflict,
                },
            );
        }

        if confirmed_protected {
            let (roots, inst) = build_solve_roots(
                &kept_installed_indices,
                &BTreeSet::new(),
                &approved_replacements,
            );
            resolution = solve_active(
                resolver,
                &request,
                inputs,
                &environment,
                policy_context,
                &roots,
                &inst,
                &mut metadata,
                resolver.limits.passes,
            )
            .await?;
        }

        // Any remaining unused candidate confirmations did not match any required action.
        for confirmation in candidate_confirmations.into_values() {
            rejected_confirmations.push(RejectedConfirmation {
                token: confirmation.token,
                reason: ConfirmationRejection::ActionMismatch,
            });
        }

        // 6. Alternatives search (only when no installed reconciliation blocked it, or on user roots).
        let (alts, alt_search) = if entries.is_empty() && !request.roots.is_empty() {
            alternatives::search(
                resolver,
                &request,
                (inputs, &environment),
                &mut metadata,
                &resolution,
                policy_context,
            )
            .await?
        } else {
            (Vec::new(), alternatives::AlternativeSearch::default())
        };

        // 7. Compute orphan suggestions (ONLY unpinned, unmodified, lockfile-tracked, managed,
        // non-explicit installed files with 0 remaining dependents — NEVER auto-deleted!).
        let orphan_suggestions = compute_orphan_suggestions(
            &resolution.graph,
            &kept_installed_indices,
            &approved_replacements,
            &unique_roots,
            &entries,
            &installed_metas,
            &identities,
            &request.loader,
            reconciliation.policy.allow_source_alternatives,
        );

        // 8. Build the final reconciled `InstallPlan`.
        let plan = build_reconciled_plan(
            resolution,
            &metadata,
            environment,
            &unique_roots,
            reconciliation.policy.clone(),
            reconciliation.relationship_choices.clone(),
            freshness,
            &entries,
            &kept_installed_indices,
            &approved_replacements,
            &replacement_outcomes,
            &removal_outcomes,
            rejected_confirmations,
            orphan_suggestions,
            alts,
            alt_search,
            snapshot_integrity,
        )?;

        if cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        Ok(plan)
    })
    .await
}

#[allow(clippy::too_many_arguments)]
fn compute_orphan_suggestions(
    graph: &DependencyGraph,
    kept_installed: &BTreeSet<usize>,
    approved_replacements: &BTreeMap<usize, Selection>,
    user_roots: &[Selection],
    entries: &[InstalledRecord],
    installed_metas: &[InstalledMeta],
    identities: &BTreeMap<&ProjectId, Option<CanonicalProjectId>>,
    loader: &Loader,
    allow_source_alternatives: bool,
) -> Vec<OrphanSuggestion> {
    if kept_installed.is_empty() {
        return Vec::new();
    }

    let mut node_by_file = BTreeMap::new();
    let mut nodes_by_pv: BTreeMap<(&ProjectId, &VersionId), Vec<NodeId>> = BTreeMap::new();
    for (id, node) in graph.nodes.iter().enumerate() {
        node_by_file.insert(&node.file, id);
        nodes_by_pv
            .entry((&node.project, &node.version))
            .or_default()
            .push(id);
    }

    let mut forward_req = vec![Vec::new(); graph.nodes.len()];
    for edge in &graph.edges {
        if (edge.role == EdgeRole::Required || edge.selected_by_user)
            && let Some(to) = edge.to
        {
            forward_req[edge.from].push(to);
        }
    }

    // Seed reachability from all user-selected roots, remaining explicit installed entries,
    // and approved replacements of explicit installed entries.
    let mut reachable = vec![false; graph.nodes.len()];
    let mut queue = VecDeque::new();
    for root in user_roots {
        if let Some(candidates) = nodes_by_pv.get(&(&root.project, &root.version)) {
            for &id in candidates {
                if root
                    .file
                    .as_ref()
                    .is_none_or(|f| *f == graph.nodes[id].file)
                    && !reachable[id]
                {
                    reachable[id] = true;
                    queue.push_back(id);
                }
            }
        }
    }
    for &idx in kept_installed {
        if entries[idx].explicit
            && let Some(file) = entries[idx]
                .selection
                .as_ref()
                .and_then(|s| s.file.as_ref())
            && let Some(&node_id) = node_by_file.get(file)
            && !reachable[node_id]
        {
            reachable[node_id] = true;
            queue.push_back(node_id);
        }
    }
    for (&idx, sel) in approved_replacements {
        if entries[idx].explicit
            && let Some(file) = &sel.file
            && let Some(&node_id) = node_by_file.get(file)
            && !reachable[node_id]
        {
            reachable[node_id] = true;
            queue.push_back(node_id);
        }
    }

    while let Some(current) = queue.pop_front() {
        for &next in &forward_req[current] {
            if !reachable[next] {
                reachable[next] = true;
                queue.push_back(next);
            }
        }
    }

    // Collect unreached orphan candidates first, then build ReverseIndex ONCE (O(N + E)).
    let candidates: Vec<usize> = kept_installed
        .iter()
        .copied()
        .filter(|&idx| {
            let entry = &entries[idx];
            if entry.explicit || !is_unprotected_managed(entry) {
                return false;
            }
            let Some(file) = entry.selection.as_ref().and_then(|s| s.file.as_ref()) else {
                return false;
            };
            !node_by_file
                .get(file)
                .is_some_and(|&node_id| reachable[node_id])
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }

    let rev_index = ReverseIndex::build(kept_installed, entries, installed_metas, identities);
    let mut suggestions = Vec::new();
    for idx in candidates {
        let reverse_impact = compute_reverse_impact_with_index(
            idx,
            None,
            kept_installed,
            &rev_index,
            entries,
            installed_metas,
            identities,
            loader,
            allow_source_alternatives,
            Some(idx),
        );
        if !reverse_impact.has_breaking_dependents() {
            suggestions.push(OrphanSuggestion {
                installed: InstalledArtifactRef::from(&entries[idx]),
                reverse_impact,
            });
        }
    }
    suggestions
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_reconciled_plan(
    result: Resolution,
    metadata: &Metadata<'_>,
    environment: Environment,
    selections: &[Selection],
    policy: InstallationPolicy,
    relationship_choices: BTreeSet<RelationshipChoice>,
    freshness: FreshnessSnapshot,
    entries: &[InstalledRecord],
    kept_installed: &BTreeSet<usize>,
    approved_replacements: &BTreeMap<usize, Selection>,
    replacement_outcomes: &BTreeMap<usize, ReplacementOutcome>,
    removal_outcomes: &BTreeMap<usize, RemovalOutcome>,
    rejected_confirmations: Vec<RejectedConfirmation>,
    orphan_suggestions: Vec<OrphanSuggestion>,
    alternatives: Vec<alternatives::Alternative>,
    alternative_search: alternatives::AlternativeSearch,
    snapshot_integrity: SnapshotIntegrity,
) -> Result<InstallPlan, SourceError> {
    let graph = result.graph;
    let compatibility = result
        .compatibility
        .expect("compatibility inputs supply an assessment");

    let mut user_selections_by_pv: BTreeMap<(&ProjectId, &VersionId), Vec<Option<&FileId>>> =
        BTreeMap::new();
    for sel in selections {
        user_selections_by_pv
            .entry((&sel.project, &sel.version))
            .or_default()
            .push(sel.file.as_ref());
    }
    let mut required_by = vec![Vec::new(); graph.nodes.len()];
    for (id, edge) in graph.edges.iter().enumerate() {
        if (edge.role == EdgeRole::Required || edge.selected_by_user)
            && let Some(target) = edge.to
        {
            required_by[target].push(id);
        }
    }

    // Lookup tables for kept installed files and approved replacement targets.
    let mut kept_by_file: BTreeMap<&FileId, usize> = BTreeMap::new();
    for &idx in kept_installed {
        if let Some(file) = entries[idx]
            .selection
            .as_ref()
            .and_then(|s| s.file.as_ref())
        {
            kept_by_file.insert(file, idx);
        }
    }
    let mut replaced_by_target_file: BTreeMap<&FileId, usize> = BTreeMap::new();
    for (&idx, sel) in approved_replacements {
        if let Some(file) = &sel.file {
            replaced_by_target_file.insert(file, idx);
        }
    }

    let mut estimate = DownloadEstimate::default();
    let mut files = Vec::with_capacity(graph.nodes.len());
    let mut actions = Vec::new();
    let mut handled_installed = BTreeSet::new();
    let mut handled_replacements = BTreeSet::new();

    for (node_id, incoming) in required_by.into_iter().enumerate() {
        let node = &graph.nodes[node_id];
        let file = metadata
            .cached_file(&node.file)
            .ok_or(SourceError::InvalidResponse)?
            .clone();
        let selected_by_user = user_selections_by_pv
            .get(&(&node.project, &node.version))
            .is_some_and(|files| files.iter().any(|f| f.is_none_or(|id| *id == node.file)));

        let manual = manual_route(&file).map(|(official_url, reason)| ManualDownload {
            file: file.id.clone(),
            official_url,
            reason,
        });

        if let Some(&inst_idx) = kept_by_file.get(&node.file) {
            handled_installed.insert(inst_idx);
            let installed_ref = InstalledArtifactRef::from(&entries[inst_idx]);
            let protected = !is_unprotected_managed(&entries[inst_idx]);

            // Check if this kept installed entry has a pending (unconfirmed or conflicting) replacement or removal.
            if let Some(outcome) = replacement_outcomes.get(&inst_idx) {
                handled_replacements.insert(inst_idx);
                let (file_action, kind, causes) = if outcome.conflict {
                    (
                        FileAction::Conflict,
                        ReconciledActionKind::Conflict {
                            reasons: vec![ConflictReason::RequiredByInstalledDependents],
                        },
                        vec![ActionCause::UnresolvedConflict],
                    )
                } else if outcome.confirmation.is_some() && !outcome.confirmed {
                    (
                        FileAction::RequiresConfirmation,
                        ReconciledActionKind::RequiresConfirmation {
                            proposed: outcome.proposed.clone(),
                        },
                        vec![ActionCause::ConfirmationRequired],
                    )
                } else {
                    (
                        FileAction::Keep,
                        ReconciledActionKind::Keep,
                        vec![if protected {
                            ActionCause::ProtectedInstalledPreserved
                        } else {
                            ActionCause::CompatibleInstalledPreserved
                        }],
                    )
                };
                files.push(PlannedFile {
                    node: node_id,
                    file: file.clone(),
                    action: file_action,
                    selected_by_user,
                    required_by: incoming.clone(),
                });
                actions.push(ReconciledAction {
                    kind,
                    node: Some(node_id),
                    installed: Some(installed_ref),
                    target: Some(outcome.target.clone()),
                    target_file: metadata
                        .cached_file(outcome.target.file.as_ref().expect("target file"))
                        .cloned(),
                    target_version_number: outcome.target_version_number.clone(),
                    selected_by_user,
                    required_by: incoming,
                    causes,
                    confirmation: outcome.confirmation.clone(),
                    confirmed: outcome.confirmed,
                    reverse_impact: Some(outcome.reverse_impact.clone()),
                    manual_download: None,
                });
                continue;
            }

            if let Some(removal) = removal_outcomes.get(&inst_idx) {
                let (file_action, kind, causes) = if removal.conflict {
                    (
                        FileAction::Conflict,
                        ReconciledActionKind::Conflict {
                            reasons: vec![ConflictReason::RequiredByInstalledDependents],
                        },
                        vec![ActionCause::UnresolvedConflict],
                    )
                } else {
                    (
                        FileAction::RequiresConfirmation,
                        ReconciledActionKind::RequiresConfirmation {
                            proposed: ProposedAction::Remove {
                                reason: RemoveReason::UserRequested,
                            },
                        },
                        vec![ActionCause::ConfirmationRequired],
                    )
                };
                files.push(PlannedFile {
                    node: node_id,
                    file: file.clone(),
                    action: file_action,
                    selected_by_user,
                    required_by: incoming.clone(),
                });
                actions.push(ReconciledAction {
                    kind,
                    node: Some(node_id),
                    installed: Some(installed_ref),
                    target: None,
                    target_file: None,
                    target_version_number: None,
                    selected_by_user: true,
                    required_by: incoming,
                    causes,
                    confirmation: removal.confirmation.clone(),
                    confirmed: removal.confirmed,
                    reverse_impact: Some(removal.reverse_impact.clone()),
                    manual_download: None,
                });
                continue;
            }

            // Cleanly kept compatible/protected installed file (NO download counted!).
            let cause = if protected {
                ActionCause::ProtectedInstalledPreserved
            } else {
                ActionCause::CompatibleInstalledPreserved
            };
            files.push(PlannedFile {
                node: node_id,
                file: file.clone(),
                action: FileAction::Keep,
                selected_by_user,
                required_by: incoming.clone(),
            });
            actions.push(ReconciledAction {
                kind: ReconciledActionKind::Keep,
                node: Some(node_id),
                installed: Some(installed_ref),
                target: Some(selection_for(node)),
                target_file: Some(file),
                target_version_number: node.version_number.clone(),
                selected_by_user,
                required_by: incoming,
                causes: vec![cause],
                confirmation: None,
                confirmed: false,
                reverse_impact: None,
                manual_download: None,
            });
            continue;
        }

        if let Some(&inst_idx) = replaced_by_target_file.get(&node.file)
            && let Some(outcome) = replacement_outcomes.get(&inst_idx)
        {
            handled_installed.insert(inst_idx);
            handled_replacements.insert(inst_idx);
            let installed_ref = InstalledArtifactRef::from(&entries[inst_idx]);
            let (file_action, kind, cause) = if let Some(ref manual_dl) = manual {
                (
                    FileAction::Manual {
                        reason: manual_dl.reason,
                    },
                    ReconciledActionKind::Manual {
                        reason: manual_dl.reason,
                    },
                    ActionCause::ManualDownloadRequired,
                )
            } else if matches!(file.download, DownloadAccess::Direct { .. }) {
                estimate.files += 1;
                match file.size_bytes {
                    Some(bytes) => estimate.known_bytes += u128::from(bytes),
                    None => estimate.unknown_sizes += 1,
                }
                match &outcome.proposed {
                    ProposedAction::Upgrade { order } => (
                        FileAction::Upgrade,
                        ReconciledActionKind::Upgrade { order: *order },
                        ActionCause::VersionUpgrade,
                    ),
                    ProposedAction::Downgrade { order } => (
                        FileAction::Downgrade,
                        ReconciledActionKind::Downgrade { order: *order },
                        ActionCause::VersionDowngrade,
                    ),
                    ProposedAction::Replace { reason, order } => (
                        FileAction::Replace,
                        ReconciledActionKind::Replace {
                            reason: *reason,
                            order: *order,
                        },
                        match reason {
                            ReplaceReason::DependencyConflict => {
                                ActionCause::ConflictingDependencyReplacement
                            }
                            ReplaceReason::PolicyReplacement => ActionCause::PolicyReplacement,
                            _ => ActionCause::UserSelection,
                        },
                    ),
                    _ => (
                        FileAction::Replace,
                        ReconciledActionKind::Replace {
                            reason: outcome.reason,
                            order: outcome.order,
                        },
                        ActionCause::UserSelection,
                    ),
                }
            } else {
                (
                    FileAction::Unavailable,
                    ReconciledActionKind::Unavailable,
                    ActionCause::ArtifactUnavailable,
                )
            };
            let mut causes = vec![cause];
            if outcome.reason == ReplaceReason::DependencyConflict
                && !causes.contains(&ActionCause::ConflictingDependencyReplacement)
            {
                causes.push(ActionCause::ConflictingDependencyReplacement);
            }
            files.push(PlannedFile {
                node: node_id,
                file: file.clone(),
                action: file_action,
                selected_by_user,
                required_by: incoming.clone(),
            });
            actions.push(ReconciledAction {
                kind,
                node: Some(node_id),
                installed: Some(installed_ref),
                target: Some(selection_for(node)),
                target_file: Some(file),
                target_version_number: node.version_number.clone(),
                selected_by_user,
                required_by: incoming,
                causes,
                confirmation: outcome.confirmation.clone(),
                confirmed: outcome.confirmed,
                reverse_impact: Some(outcome.reverse_impact.clone()),
                manual_download: manual,
            });
            continue;
        }

        // Newly added file (install, manual download, or unavailable).
        let (file_action, kind, cause) = if matches!(file.download, DownloadAccess::Direct { .. }) {
            estimate.files += 1;
            match file.size_bytes {
                Some(bytes) => estimate.known_bytes += u128::from(bytes),
                None => estimate.unknown_sizes += 1,
            }
            (
                FileAction::Add,
                ReconciledActionKind::Install,
                if selected_by_user {
                    ActionCause::UserSelection
                } else {
                    ActionCause::RequiredDependency
                },
            )
        } else if let Some(ref manual_dl) = manual {
            (
                FileAction::Manual {
                    reason: manual_dl.reason,
                },
                ReconciledActionKind::Manual {
                    reason: manual_dl.reason,
                },
                ActionCause::ManualDownloadRequired,
            )
        } else {
            (
                FileAction::Unavailable,
                ReconciledActionKind::Unavailable,
                ActionCause::ArtifactUnavailable,
            )
        };
        files.push(PlannedFile {
            node: node_id,
            file: file.clone(),
            action: file_action,
            selected_by_user,
            required_by: incoming.clone(),
        });
        actions.push(ReconciledAction {
            kind,
            node: Some(node_id),
            installed: None,
            target: Some(selection_for(node)),
            target_file: Some(file),
            target_version_number: node.version_number.clone(),
            selected_by_user,
            required_by: incoming,
            causes: vec![cause],
            confirmation: None,
            confirmed: false,
            reverse_impact: None,
            manual_download: manual,
        });
    }

    // Emit actions for installed entries that were NOT represented as graph nodes:
    // - approved removals
    // - blocked/unconfirmed removals of untracked/unknown/excluded-source files
    // - kept untracked/unknown/excluded-source files (NEVER dropped!)
    for (idx, entry) in entries.iter().enumerate() {
        if handled_installed.contains(&idx) {
            continue;
        }
        let installed_ref = InstalledArtifactRef::from(entry);
        if let Some(removal) = removal_outcomes.get(&idx) {
            let (kind, causes) = if removal.conflict {
                (
                    ReconciledActionKind::Conflict {
                        reasons: vec![ConflictReason::RequiredByInstalledDependents],
                    },
                    vec![ActionCause::UnresolvedConflict],
                )
            } else if removal.confirmation.is_some() && !removal.confirmed {
                (
                    ReconciledActionKind::RequiresConfirmation {
                        proposed: ProposedAction::Remove {
                            reason: RemoveReason::UserRequested,
                        },
                    },
                    vec![ActionCause::ConfirmationRequired],
                )
            } else {
                (
                    ReconciledActionKind::Remove {
                        reason: RemoveReason::UserRequested,
                    },
                    vec![ActionCause::UserRequestedRemoval],
                )
            };
            actions.push(ReconciledAction {
                kind,
                node: None,
                installed: Some(installed_ref),
                target: None,
                target_file: None,
                target_version_number: None,
                selected_by_user: true,
                required_by: Vec::new(),
                causes,
                confirmation: removal.confirmation.clone(),
                confirmed: removal.confirmed,
                reverse_impact: Some(removal.reverse_impact.clone()),
                manual_download: None,
            });
        } else if let Some(outcome) = replacement_outcomes.get(&idx)
            && !handled_replacements.contains(&idx)
        {
            let (kind, causes) = if outcome.conflict {
                (
                    ReconciledActionKind::Conflict {
                        reasons: vec![ConflictReason::RequiredByInstalledDependents],
                    },
                    vec![ActionCause::UnresolvedConflict],
                )
            } else if approved_replacements.contains_key(&idx) {
                (
                    ReconciledActionKind::Conflict {
                        reasons: vec![ConflictReason::IncompatibleArtifact],
                    },
                    vec![ActionCause::UnresolvedConflict],
                )
            } else {
                (
                    ReconciledActionKind::RequiresConfirmation {
                        proposed: outcome.proposed.clone(),
                    },
                    vec![ActionCause::ConfirmationRequired],
                )
            };
            actions.push(ReconciledAction {
                kind,
                node: None,
                installed: Some(installed_ref),
                target: Some(outcome.target.clone()),
                target_file: outcome
                    .target
                    .file
                    .as_ref()
                    .and_then(|f| metadata.cached_file(f))
                    .cloned(),
                target_version_number: outcome.target_version_number.clone(),
                selected_by_user: true,
                required_by: Vec::new(),
                causes,
                confirmation: outcome.confirmation.clone(),
                confirmed: outcome.confirmed,
                reverse_impact: Some(outcome.reverse_impact.clone()),
                manual_download: None,
            });
        } else {
            let cause = if is_unprotected_managed(entry) {
                ActionCause::CompatibleInstalledPreserved
            } else {
                ActionCause::ProtectedInstalledPreserved
            };
            actions.push(ReconciledAction {
                kind: ReconciledActionKind::Keep,
                node: None,
                installed: Some(installed_ref),
                target: entry.selection.clone(),
                target_file: None,
                target_version_number: entry.version_number.clone(),
                selected_by_user: false,
                required_by: Vec::new(),
                causes: vec![cause],
                confirmation: None,
                confirmed: false,
                reverse_impact: None,
                manual_download: None,
            });
        }
    }

    // Aggregate reverse dependency coverage across destructive actions (or overall installed set).
    let reverse_coverage = aggregate_reverse_coverage(&actions);

    let has_conflict = actions
        .iter()
        .any(|a| matches!(a.kind, ReconciledActionKind::Conflict { .. }));
    let has_unconfirmed = actions
        .iter()
        .any(|a| matches!(a.kind, ReconciledActionKind::RequiresConfirmation { .. }));
    let has_manual = actions
        .iter()
        .any(|a| matches!(a.kind, ReconciledActionKind::Manual { .. }));
    let has_unavailable = actions
        .iter()
        .any(|a| matches!(a.kind, ReconciledActionKind::Unavailable));
    let has_indeterminate_order = actions.iter().any(|a| {
        matches!(
            a.kind,
            ReconciledActionKind::Replace {
                order: VersionOrder::Indeterminate(_),
                ..
            }
        )
    });
    let has_incomplete_destructive_reverse = actions.iter().any(|a| {
        matches!(
            a.kind,
            ReconciledActionKind::Remove { .. }
                | ReconciledActionKind::Upgrade { .. }
                | ReconciledActionKind::Downgrade { .. }
                | ReconciledActionKind::Replace { .. }
        ) && a
            .reverse_impact
            .as_ref()
            .is_some_and(|imp| imp.coverage != ReverseDependencyCoverage::Complete)
    });

    let empty_and_nothing_planned = actions.is_empty();
    let status = if compatibility.state == State::Incompatible
        || has_conflict
        || has_unconfirmed
        || !rejected_confirmations.is_empty()
        || empty_and_nothing_planned
    {
        PlanStatus::Blocked
    } else if compatibility.state == State::CompatibleMetadata
        && graph.is_complete()
        && !has_manual
        && !has_unavailable
        && !has_indeterminate_order
        && !has_incomplete_destructive_reverse
        && snapshot_integrity.complete
        && !snapshot_integrity.stale
    {
        PlanStatus::FullyResolved
    } else {
        PlanStatus::PartiallyResolved
    };

    Ok(InstallPlan::from_reconciliation(
        result.revision,
        environment,
        selections.to_vec(),
        graph,
        compatibility,
        files,
        estimate,
        status,
        policy,
        relationship_choices,
        alternative_search,
        alternatives,
        freshness,
        actions,
        rejected_confirmations,
        orphan_suggestions,
        reverse_coverage,
        snapshot_integrity,
    ))
}

fn aggregate_reverse_coverage(actions: &[ReconciledAction]) -> ReverseDependencyCoverage {
    let mut saw_any = false;
    let mut saw_complete = false;
    let mut saw_partial = false;
    let mut saw_unavailable = false;
    for action in actions {
        if let Some(impact) = &action.reverse_impact {
            saw_any = true;
            match impact.coverage {
                ReverseDependencyCoverage::Complete => saw_complete = true,
                ReverseDependencyCoverage::Partial => saw_partial = true,
                ReverseDependencyCoverage::Unavailable => saw_unavailable = true,
            }
        }
    }
    if !saw_any {
        ReverseDependencyCoverage::Complete
    } else if saw_partial || (saw_complete && saw_unavailable) {
        ReverseDependencyCoverage::Partial
    } else if saw_unavailable {
        ReverseDependencyCoverage::Unavailable
    } else {
        ReverseDependencyCoverage::Complete
    }
}
