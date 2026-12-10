//! Read-only installation preview and installed-state reconciliation.

use std::collections::BTreeSet;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use super::alternatives::{Alternative, AlternativeChange, AlternativeSearch, ManualDownload};
pub use super::freshness::{
    ActionConfirmation, ActionFingerprint, ConfirmationReason, ConfirmationRejection,
    ConfirmationRequirement, ConfirmationToken, FreshnessCheck, FreshnessSnapshot,
    RejectedConfirmation, SnapshotFingerprint, SnapshotIntegrity, StaleReason,
    build_context_state_digest, compute_freshness_snapshot,
    compute_freshness_snapshot_with_state_digest,
};
pub use super::policy::{ChannelPolicy, InstallationPolicy, ManualReason, RelationshipChoice};
pub use super::reconcile::{
    ActionCause, ConflictReason, CoverageGap, CoverageGapReason, DependentImpact, DependentKind,
    InstalledArtifactRef, InstalledOrigin, InstalledRecord, InstalledSnapshot, OrphanSuggestion,
    PinMode, ProposedAction, ReconciledAction, ReconciledActionKind, ReconciliationRequest,
    RemovalRequest, RemoveReason, ReplaceReason, ReverseDependencyCoverage,
    ReverseDependencyImpact,
};
use super::{ResolveRequest, Resolver, policy::manual_route, reconcile};
pub use crate::dependencies::compatibility::versions::{VersionOrder, VersionOrderUncertainty};
use crate::{
    dependencies::{
        compatibility::{Environment, GraphAssessment, Inputs},
        graph::{DependencyGraph, EdgeId, NodeId, Selection},
    },
    providers::{File, SourceError},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanStatus {
    FullyResolved,
    PartiallyResolved,
    Blocked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAction {
    Add,
    Keep,
    Upgrade,
    Downgrade,
    Replace,
    Remove,
    Manual {
        reason: ManualReason,
    },
    RequiresConfirmation,
    Conflict,
    /// The snapshot cannot supply this file as a new installation.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedFile {
    /// Project and version IDs are on the graph node. The exact file snapshot
    /// carries the source's access decision, hashes, size and provenance.
    pub node: NodeId,
    pub file: File,
    pub action: FileAction,
    pub selected_by_user: bool,
    pub required_by: Vec<EdgeId>,
}

impl PlannedFile {
    pub fn manual_download(&self) -> Option<ManualDownload> {
        let FileAction::Manual { reason } = self.action else {
            return None;
        };
        let (official_url, _) = manual_route(&self.file)?;
        Some(ManualDownload {
            file: self.file.id.clone(),
            official_url,
            reason,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DownloadEstimate {
    pub files: usize,
    pub known_bytes: u128,
    pub unknown_sizes: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallPlan {
    revision: Uuid,
    environment: Environment,
    selections: Vec<Selection>,
    graph: DependencyGraph,
    compatibility: GraphAssessment,
    files: Vec<PlannedFile>,
    estimate: DownloadEstimate,
    status: PlanStatus,
    policy: InstallationPolicy,
    relationship_choices: BTreeSet<RelationshipChoice>,
    alternative_search: AlternativeSearch,
    alternatives: Vec<Alternative>,
    freshness: FreshnessSnapshot,
    actions: Vec<ReconciledAction>,
    rejected_confirmations: Vec<RejectedConfirmation>,
    orphan_suggestions: Vec<OrphanSuggestion>,
    reverse_coverage: ReverseDependencyCoverage,
    snapshot_integrity: SnapshotIntegrity,
}

impl InstallPlan {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_reconciliation(
        revision: Uuid,
        environment: Environment,
        selections: Vec<Selection>,
        graph: DependencyGraph,
        compatibility: GraphAssessment,
        files: Vec<PlannedFile>,
        estimate: DownloadEstimate,
        status: PlanStatus,
        policy: InstallationPolicy,
        relationship_choices: BTreeSet<RelationshipChoice>,
        alternative_search: AlternativeSearch,
        alternatives: Vec<Alternative>,
        freshness: FreshnessSnapshot,
        actions: Vec<ReconciledAction>,
        rejected_confirmations: Vec<RejectedConfirmation>,
        orphan_suggestions: Vec<OrphanSuggestion>,
        reverse_coverage: ReverseDependencyCoverage,
        snapshot_integrity: SnapshotIntegrity,
    ) -> Self {
        Self {
            revision,
            environment,
            selections,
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
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
    }

    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub fn graph(&self) -> &DependencyGraph {
        &self.graph
    }

    pub fn compatibility(&self) -> &GraphAssessment {
        &self.compatibility
    }

    pub fn files(&self) -> &[PlannedFile] {
        &self.files
    }

    pub fn download_estimate(&self) -> DownloadEstimate {
        self.estimate
    }

    pub fn policy(&self) -> &InstallationPolicy {
        &self.policy
    }

    pub fn relationship_choices(&self) -> &BTreeSet<RelationshipChoice> {
        &self.relationship_choices
    }

    pub fn alternatives(&self) -> &[Alternative] {
        &self.alternatives
    }

    pub fn alternative_search(&self) -> &AlternativeSearch {
        &self.alternative_search
    }

    pub fn status(&self) -> PlanStatus {
        self.status
    }

    pub fn freshness(&self) -> &FreshnessSnapshot {
        &self.freshness
    }

    pub fn actions(&self) -> &[ReconciledAction] {
        &self.actions
    }

    /// Unconfirmed action requirements that must be explicitly confirmed for
    /// this plan's exact revision and snapshot before execution.
    pub fn confirmation_requirements(&self) -> Vec<&ConfirmationRequirement> {
        self.actions
            .iter()
            .filter(|action| {
                matches!(
                    action.kind,
                    ReconciledActionKind::RequiresConfirmation { .. }
                ) && !action.confirmed
            })
            .filter_map(|action| action.confirmation.as_ref())
            .collect()
    }

    pub fn rejected_confirmations(&self) -> &[RejectedConfirmation] {
        &self.rejected_confirmations
    }

    pub fn orphan_suggestions(&self) -> &[OrphanSuggestion] {
        &self.orphan_suggestions
    }

    pub fn reverse_coverage(&self) -> ReverseDependencyCoverage {
        self.reverse_coverage
    }

    pub fn snapshot_integrity(&self) -> SnapshotIntegrity {
        self.snapshot_integrity
    }

    /// Marks this plan as stale/incomplete/blocked when post-resolution consistency
    /// checks detect that the profile, lockfile, or game directory changed
    /// while the plan was being calculated.
    pub fn with_concurrent_change(mut self) -> Self {
        self.snapshot_integrity.stale = true;
        self.snapshot_integrity.complete = false;
        self.status = PlanStatus::Blocked;
        self
    }

    /// Verify that this plan still matches the current revision, profile revision,
    /// and normalized input snapshot.
    pub fn verify_freshness(&self, current: &FreshnessSnapshot) -> FreshnessCheck {
        let mut reasons = Vec::new();
        if self.freshness.revision != current.revision {
            reasons.push(StaleReason::RevisionMismatch {
                expected: self.freshness.revision,
                actual: current.revision,
            });
        }
        if self.freshness.profile_revision != current.profile_revision {
            reasons.push(StaleReason::ProfileRevisionMismatch {
                expected: self.freshness.profile_revision,
                actual: current.profile_revision,
            });
        }
        if self.freshness.snapshot_fingerprint != current.snapshot_fingerprint {
            reasons.push(StaleReason::InputsChanged {
                expected: self.freshness.snapshot_fingerprint.clone(),
                actual: current.snapshot_fingerprint.clone(),
            });
        }
        if !self.snapshot_integrity.complete {
            reasons.push(StaleReason::IncompleteSnapshot);
        }
        if self.snapshot_integrity.stale {
            reasons.push(StaleReason::ConcurrentModification);
        }
        if reasons.is_empty() {
            FreshnessCheck::Fresh
        } else {
            FreshnessCheck::Stale(reasons)
        }
    }

    /// Pre-execution gate for future transactional installers (E07): checks plan
    /// freshness against the live snapshot and ensures all confirmations are valid,
    /// the dependency graph is complete, no required artifacts are unavailable,
    /// snapshot integrity is intact, and the plan is not blocked.
    pub fn verify_executable(&self, current: &FreshnessSnapshot) -> FreshnessCheck {
        let mut reasons = match self.verify_freshness(current) {
            FreshnessCheck::Fresh => Vec::new(),
            FreshnessCheck::Stale(reasons) => reasons,
        };
        let missing = self.confirmation_requirements().len();
        if missing > 0 {
            reasons.push(StaleReason::MissingConfirmations { count: missing });
        }
        if !self.rejected_confirmations.is_empty() {
            reasons.push(StaleReason::RejectedConfirmations {
                count: self.rejected_confirmations.len(),
            });
        }
        if self.status == PlanStatus::Blocked {
            reasons.push(StaleReason::PlanBlocked);
        }
        if !self.graph.is_complete() {
            reasons.push(StaleReason::IncompleteGraph);
        }
        let unavailable_count = self
            .actions
            .iter()
            .filter(|a| matches!(a.kind, ReconciledActionKind::Unavailable))
            .count();
        if unavailable_count > 0 {
            reasons.push(StaleReason::UnavailableArtifacts {
                count: unavailable_count,
            });
        }
        if reasons.is_empty() {
            FreshnessCheck::Fresh
        } else {
            FreshnessCheck::Stale(reasons)
        }
    }
}

impl Resolver<'_> {
    /// Preview installation or reconciliation against `inputs.installed` using
    /// the registered sources and their per-file access decisions.
    pub async fn preview_installation(
        &self,
        request: ResolveRequest<'_>,
        inputs: &Inputs<'_>,
        cancel: CancellationToken,
    ) -> Result<InstallPlan, SourceError> {
        self.preview_installation_with_policy(
            request,
            inputs,
            &InstallationPolicy::default(),
            &BTreeSet::new(),
            cancel,
        )
        .await
    }

    pub async fn preview_installation_with_policy(
        &self,
        request: ResolveRequest<'_>,
        inputs: &Inputs<'_>,
        policy: &InstallationPolicy,
        relationship_choices: &BTreeSet<RelationshipChoice>,
        cancel: CancellationToken,
    ) -> Result<InstallPlan, SourceError> {
        let snapshot = InstalledSnapshot::default();
        let reconciliation = ReconciliationRequest {
            policy,
            relationship_choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        };
        self.preview_reconciliation(request, inputs, &reconciliation, cancel)
            .await
    }

    /// Preview reconciliation against an explicit read-only lockfile and profile
    /// snapshot, enforcing pin/manual/unknown protections, reverse dependency
    /// checks, and revision-scoped per-action confirmations.
    pub async fn preview_reconciliation(
        &self,
        request: ResolveRequest<'_>,
        inputs: &Inputs<'_>,
        reconciliation: &ReconciliationRequest<'_>,
        cancel: CancellationToken,
    ) -> Result<InstallPlan, SourceError> {
        self.preview_profile_reconciliation(
            request,
            inputs,
            reconciliation,
            SnapshotIntegrity::default(),
            None,
            cancel,
        )
        .await
    }

    /// Preview reconciliation against a real profile snapshot carrying
    /// completeness/staleness flags and a full state digest.
    pub async fn preview_profile_reconciliation(
        &self,
        request: ResolveRequest<'_>,
        inputs: &Inputs<'_>,
        reconciliation: &ReconciliationRequest<'_>,
        snapshot_integrity: SnapshotIntegrity,
        snapshot_state_digest: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<InstallPlan, SourceError> {
        reconcile::execute_reconciliation(
            self,
            request,
            inputs,
            reconciliation,
            snapshot_integrity,
            snapshot_state_digest,
            cancel,
        )
        .await
    }
}
