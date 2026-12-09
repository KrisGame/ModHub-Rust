//! Directed, operation-scoped dependency graph. Indices refer to this snapshot.

use super::{ProjectIdentity, evaluation::AssessedRelationship};
use crate::providers::{FileId, ProjectId, SourceError, VersionId};

pub type NodeId = usize;
pub type EdgeId = usize;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Selection {
    pub project: ProjectId,
    pub version: VersionId,
    pub file: Option<FileId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub identity: ProjectIdentity,
    pub project: ProjectId,
    pub version: VersionId,
    pub version_number: Option<String>,
    pub file: FileId,
    pub filename: String,
    /// Shortest distance from a selected root, including through shared dependencies.
    pub depth: usize,
    pub(crate) parent: Option<EdgeId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeRole {
    Required,
    Runtime,
    Incompatible,
    Advisory,
    Inferred,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: NodeId,
    /// Bound artifact, when known. The original target remains on the relationship.
    pub to: Option<NodeId>,
    pub role: EdgeRole,
    pub selected_by_user: bool,
    pub relationship: AssessedRelationship,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Limit {
    Depth,
    Nodes,
    Edges,
    Requests,
    Payload,
    Passes,
    Alternatives,
    Time,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Problem {
    SourceExcluded(crate::providers::Source),
    ChannelExcluded(Option<crate::providers::ReleaseChannel>),
    AutomaticDownloadForbidden,
    DownloadAccessUnknown,
    UnresolvedRelationshipSelection,
    MissingVersion,
    MissingFile,
    FileUnavailable,
    AmbiguousFile,
    AmbiguousIdentity,
    UnresolvedTarget,
    UnknownRelationKind,
    IncompleteVersionList,
    GameVersionMismatch,
    LoaderMismatch,
    UnknownCompatibility,
    UnsupportedConstraint,
    UnknownDependencySide,
    RuntimeConstraint {
        subject: super::compatibility::Subject,
        field: super::compatibility::Field,
        expected: String,
        actual: Option<String>,
        verdict: super::compatibility::versions::Verdict,
    },
    PinnedConflict {
        selection: Selection,
    },
    ArtifactCompatibility(Box<super::compatibility::Assessment>),
    VersionConstraint {
        subject: super::compatibility::Subject,
        expected: String,
        actual: Option<String>,
        verdict: super::compatibility::versions::Verdict,
    },
    OptionalConstraint {
        target: NodeId,
        expected: String,
        actual: Option<String>,
        verdict: super::compatibility::versions::Verdict,
    },
    DuplicateModId {
        mod_id: String,
        nodes: Vec<NodeId>,
        confirmed: bool,
    },
    ConflictingEvidence,
    VersionConflict {
        nodes: Vec<NodeId>,
        edges: Vec<EdgeId>,
    },
    Incompatible {
        target: NodeId,
    },
    Provider(SourceError),
    Limit(Limit),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Issue {
    pub root: Option<Selection>,
    pub node: Option<NodeId>,
    pub edge: Option<EdgeId>,
    pub problem: Problem,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DependencyGraph {
    pub roots: Vec<NodeId>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// DFS back edges, including any self-loops, in deterministic traversal order.
    pub cycles: Vec<EdgeId>,
    pub issues: Vec<Issue>,
}

impl DependencyGraph {
    pub fn is_complete(&self) -> bool {
        self.issues.is_empty()
    }

    /// One shortest explanation path, in root-to-target order.
    pub fn path_to(&self, node: NodeId) -> Option<Vec<EdgeId>> {
        let mut path = Vec::new();
        let mut current = self.nodes.get(node)?;
        while let Some(edge) = current.parent {
            path.push(edge);
            current = &self.nodes[self.edges[edge].from];
        }
        path.reverse();
        Some(path)
    }

    pub(crate) fn detect_cycles(&mut self) {
        let mut outgoing = vec![Vec::new(); self.nodes.len()];
        for (index, edge) in self.edges.iter().enumerate() {
            if (edge.role == EdgeRole::Required || edge.selected_by_user)
                && let Some(target) = edge.to
            {
                outgoing[edge.from].push((index, target));
            }
        }
        let mut visited = vec![false; self.nodes.len()];
        let mut active = vec![false; self.nodes.len()];
        for &root in &self.roots {
            if visited[root] {
                continue;
            }
            visited[root] = true;
            active[root] = true;
            let mut stack = vec![(root, outgoing[root].iter())];
            while let Some((node, edges)) = stack.last_mut() {
                if let Some(&(edge, target)) = edges.next() {
                    if active[target] {
                        self.cycles.push(edge);
                    } else if !visited[target] {
                        visited[target] = true;
                        active[target] = true;
                        stack.push((target, outgoing[target].iter()));
                    }
                } else {
                    active[*node] = false;
                    stack.pop();
                }
            }
        }
    }
}
