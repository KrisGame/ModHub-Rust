//! Read-only installation preview for a new build.

use std::collections::BTreeSet;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::alternatives;
pub use super::alternatives::{Alternative, AlternativeChange, AlternativeSearch, ManualDownload};
pub use super::policy::{ChannelPolicy, InstallationPolicy, ManualReason, RelationshipChoice};
use super::{
    Metadata, Resolution, ResolveRequest, Resolver,
    compatibility::bounded_inputs,
    policy::{PolicyContext, manual_route},
};
use crate::{
    dependencies::{
        compatibility::{Environment, GraphAssessment, Inputs, State},
        graph::{DependencyGraph, EdgeId, EdgeRole, NodeId, Selection},
    },
    providers::{DownloadAccess, File, SourceError, with_cancellation},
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
    Manual {
        reason: ManualReason,
    },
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
}

impl InstallPlan {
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
}

impl Resolver<'_> {
    /// Preview additions to an empty build using the registered sources and
    /// their per-file access decisions. The caller owns revision invalidation.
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
        if !inputs.installed.is_empty()
            || request.roots.is_empty()
            || request.roots.len() > self.limits.nodes
            || request.memberships.len() > super::MAX_MEMBERSHIPS
            || relationship_choices.len() > 64
            || !bounded_inputs(inputs)
        {
            return Err(SourceError::InvalidRequest);
        }
        let environment = Environment {
            game_version: request.game_version.clone(),
            loader: request.loader.clone(),
            loader_version: inputs.loader_version.clone(),
            java_version: inputs.java_version.clone(),
            side: inputs.side,
        };
        let policy_context = PolicyContext {
            settings: policy,
            choices: relationship_choices,
            forced: None,
        };
        with_cancellation(&cancel, async {
            let _slot = self
                .operations
                .acquire()
                .await
                .expect("resolver owns semaphore");
            let mut metadata =
                Metadata::new(&self.providers, self.limits, cancel.child_token(), true);
            let resolution = self
                .solve(
                    &request,
                    Some((inputs, &environment)),
                    &mut metadata,
                    Some(policy_context),
                    self.limits.passes,
                )
                .await?;
            let (alternatives, search) = alternatives::search(
                self,
                &request,
                (inputs, &environment),
                &mut metadata,
                &resolution,
                policy_context,
            )
            .await?;
            let mut plan = build_plan(resolution, &metadata, environment, request.roots)?;
            plan.policy = policy.clone();
            plan.relationship_choices = relationship_choices.clone();
            plan.alternatives = alternatives;
            plan.alternative_search = search;
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            Ok(plan)
        })
        .await
    }
}

fn build_plan(
    result: Resolution,
    metadata: &Metadata<'_>,
    environment: Environment,
    selections: &[Selection],
) -> Result<InstallPlan, SourceError> {
    let graph = result.graph;
    let compatibility = result
        .compatibility
        .expect("compatibility inputs supply an assessment");
    let roots: BTreeSet<_> = graph.roots.iter().copied().collect();
    let mut required_by = vec![Vec::new(); graph.nodes.len()];
    for (id, edge) in graph.edges.iter().enumerate() {
        if (edge.role == EdgeRole::Required || edge.selected_by_user)
            && let Some(target) = edge.to
        {
            required_by[target].push(id);
        }
    }

    let mut estimate = DownloadEstimate::default();
    let mut files = Vec::with_capacity(graph.nodes.len());
    for (node, required_by) in required_by.into_iter().enumerate() {
        let file = metadata
            .cached_file(&graph.nodes[node].file)
            .ok_or(SourceError::InvalidResponse)?
            .clone();
        let action = if matches!(file.download, DownloadAccess::Direct { .. }) {
            estimate.files += 1;
            match file.size_bytes {
                Some(bytes) => estimate.known_bytes += u128::from(bytes),
                None => estimate.unknown_sizes += 1,
            }
            FileAction::Add
        } else if let Some((_, reason)) = manual_route(&file) {
            FileAction::Manual { reason }
        } else {
            FileAction::Unavailable
        };
        files.push(PlannedFile {
            node,
            file,
            action,
            selected_by_user: roots.contains(&node),
            required_by,
        });
    }

    let has_manual = files
        .iter()
        .any(|entry| matches!(entry.action, FileAction::Manual { .. }));
    let status =
        if compatibility.state == State::Incompatible || (estimate.files == 0 && !has_manual) {
            PlanStatus::Blocked
        } else if compatibility.state == State::CompatibleMetadata
            && graph.is_complete()
            && estimate.files == files.len()
        {
            PlanStatus::FullyResolved
        } else {
            PlanStatus::PartiallyResolved
        };
    Ok(InstallPlan {
        revision: result.revision,
        environment,
        selections: selections
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        graph,
        compatibility,
        files,
        estimate,
        status,
        policy: InstallationPolicy::default(),
        relationship_choices: BTreeSet::new(),
        alternative_search: AlternativeSearch::default(),
        alternatives: Vec::new(),
    })
}
