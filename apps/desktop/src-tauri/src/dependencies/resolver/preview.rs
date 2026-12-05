//! Read-only installation preview for a new build.

use std::collections::BTreeSet;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Metadata, Resolution, ResolveRequest, Resolver};
use crate::{
    dependencies::{
        compatibility::{Environment, GraphAssessment, Inputs, State},
        graph::{DependencyGraph, EdgeId, EdgeRole, NodeId, Selection},
    },
    providers::{DownloadAccess, File, SourceError},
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
        if !inputs.installed.is_empty() {
            return Err(SourceError::InvalidRequest);
        }
        let roots = request.roots;
        self.run(
            request,
            Some(inputs),
            cancel,
            true,
            |result, metadata, environment| {
                build_plan(
                    result,
                    metadata,
                    environment
                        .expect("compatibility inputs supply the environment")
                        .clone(),
                    roots,
                )
            },
        )
        .await?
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
        if edge.role == EdgeRole::Required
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

    let status = if compatibility.state == State::Incompatible || estimate.files == 0 {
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
    })
}
