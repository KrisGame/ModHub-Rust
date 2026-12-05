//! Bounded metadata resolution for a caller-owned revision. All observations
//! and provider snapshots are held in memory for this operation.

mod metadata;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use tokio::{sync::Semaphore, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    DependencyObservation, EvidenceSource, EvidenceStatus, ProjectIdentity, RelationContext,
    RelationKind, RelationTarget,
    evaluation::{AssessedRelationship, evaluate_for_resolution},
    graph::{
        DependencyGraph, Edge, EdgeId, EdgeRole, Issue, Limit, Node, NodeId, Problem, Selection,
    },
    literal_version_constraint,
};
use crate::{
    matching::{Artifact, CanonicalProjectId, catalog::Membership},
    providers::{
        ContentProvider, DownloadAccess, File, FileId, GameVersion, Loader, ProjectId, Source,
        SourceError, Version, with_cancellation,
    },
};
use metadata::{MAX_OBSERVATIONS_PER_NODE, Metadata};

const MAX_EXTRA_OBSERVATIONS: usize = 4_096;
const MAX_MEMBERSHIPS: usize = 1_024;
const MAX_OPERATIONS: usize = 2;

#[derive(Clone, Copy, Debug)]
pub struct ResolveLimits {
    pub depth: usize,
    pub nodes: usize,
    pub edges: usize,
    pub requests: usize,
    pub passes: usize,
    pub time: Duration,
}

impl Default for ResolveLimits {
    fn default() -> Self {
        Self {
            depth: 32,
            nodes: 1_024,
            edges: 8_192,
            requests: 2_500,
            passes: 4,
            time: Duration::from_secs(30),
        }
    }
}

impl ResolveLimits {
    fn bounded(self) -> Self {
        Self {
            depth: self.depth.min(128),
            nodes: self.nodes.min(2_048),
            edges: self.edges.min(16_384),
            requests: self.requests.min(4_096),
            passes: self.passes.clamp(1, 8),
            time: self.time.min(Duration::from_secs(60)),
        }
    }
}

pub struct ResolveRequest<'a> {
    /// Consumer compares this with the current revision before publishing.
    pub revision: Uuid,
    pub roots: &'a [Selection],
    pub game_version: GameVersion,
    pub loader: Loader,
    pub memberships: &'a [Membership],
    /// In-memory Discovery or local observations, scoped to the selected roots
    /// and artifacts. No description or archive is fetched by this operation.
    pub observations: &'a [DependencyObservation],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub requests: usize,
    pub version_pages: usize,
    pub version_details: usize,
    pub policy_requests: usize,
    pub passes: usize,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    pub revision: Uuid,
    pub game_version: GameVersion,
    pub loader: Loader,
    pub graph: DependencyGraph,
    pub stats: Stats,
}

pub struct Resolver<'a> {
    providers: BTreeMap<Source, &'a dyn ContentProvider>,
    limits: ResolveLimits,
    operations: Semaphore,
}

impl<'a> Resolver<'a> {
    pub fn new(
        providers: impl IntoIterator<Item = &'a dyn ContentProvider>,
        limits: ResolveLimits,
    ) -> Result<Self, SourceError> {
        let mut by_source = BTreeMap::new();
        for provider in providers {
            if by_source.insert(provider.source(), provider).is_some() {
                return Err(SourceError::InvalidRequest);
            }
        }
        Ok(Self {
            providers: by_source,
            limits: limits.bounded(),
            operations: Semaphore::new(MAX_OPERATIONS),
        })
    }

    /// The caller can supply a child token of JobContext or the active view.
    /// Cancelled operations return no snapshot. Callers also match revision at
    /// publication, covering cancellation racing with a completed result.
    pub async fn resolve(
        &self,
        request: ResolveRequest<'_>,
        cancel: CancellationToken,
    ) -> Result<Resolution, SourceError> {
        if request.roots.is_empty() || request.memberships.len() > MAX_MEMBERSHIPS {
            return Err(SourceError::InvalidRequest);
        }
        with_cancellation(&cancel, async {
            let _slot = self
                .operations
                .acquire()
                .await
                .expect("resolver owns semaphore");
            let mut metadata = Metadata::new(&self.providers, self.limits, cancel.child_token());
            let mut preferences = BTreeMap::new();
            let graph = loop {
                metadata.stats.passes += 1;
                let mut pass = Pass::new(&request, &mut metadata, &preferences);
                pass.build().await;
                let next = pass.reconcile();
                let mut graph = pass.graph;
                if next.is_empty() {
                    break graph;
                }
                if metadata.stats.passes == self.limits.passes
                    || next
                        .iter()
                        .all(|(key, value)| preferences.get(key) == Some(value))
                {
                    graph.issues.push(issue(Problem::Limit(Limit::Passes)));
                    break graph;
                }
                preferences.extend(next);
            };
            let mut graph = graph;
            graph.detect_cycles();
            metadata.stats.depth = graph.nodes.iter().map(|node| node.depth).max().unwrap_or(0);
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            if graph
                .issues
                .iter()
                .any(|issue| issue.problem == Problem::Provider(SourceError::Cancelled))
            {
                return Err(SourceError::Cancelled);
            }
            Ok(Resolution {
                revision: request.revision,
                game_version: request.game_version,
                loader: request.loader,
                graph,
                stats: metadata.stats,
            })
        })
        .await
    }
}

struct Pass<'a, 'r, 'p> {
    request: &'a ResolveRequest<'r>,
    metadata: &'a mut Metadata<'p>,
    preferences: &'a BTreeMap<ProjectIdentity, Selection>,
    graph: DependencyGraph,
    by_file: BTreeMap<FileId, NodeId>,
    by_version: BTreeMap<crate::providers::VersionId, Vec<NodeId>>,
    by_project: BTreeMap<ProjectIdentity, Vec<NodeId>>,
    observations: BTreeMap<&'r ProjectId, Vec<&'r DependencyObservation>>,
    identities: BTreeMap<&'r ProjectId, Option<CanonicalProjectId>>,
}

fn issue(problem: Problem) -> Issue {
    Issue {
        root: None,
        node: None,
        edge: None,
        problem,
    }
}

impl<'a, 'r, 'p> Pass<'a, 'r, 'p> {
    fn new(
        request: &'a ResolveRequest<'r>,
        metadata: &'a mut Metadata<'p>,
        preferences: &'a BTreeMap<ProjectIdentity, Selection>,
    ) -> Self {
        Self {
            request,
            metadata,
            preferences,
            graph: DependencyGraph::default(),
            by_file: BTreeMap::new(),
            by_version: BTreeMap::new(),
            by_project: BTreeMap::new(),
            observations: BTreeMap::new(),
            identities: matching_identities(request.memberships),
        }
    }

    fn identity(&self, project: &ProjectId) -> Result<ProjectIdentity, Problem> {
        match self.identities.get(project) {
            Some(Some(id)) => Ok(ProjectIdentity::Canonical(*id)),
            Some(None) => Err(Problem::AmbiguousIdentity),
            None => Ok(ProjectIdentity::Source(project.clone())),
        }
    }

    async fn build(&mut self) {
        if self.request.observations.len() > MAX_EXTRA_OBSERVATIONS {
            self.graph
                .issues
                .push(issue(Problem::Limit(Limit::Payload)));
        } else {
            for observation in self.request.observations {
                self.observations
                    .entry(&observation.origin.project)
                    .or_default()
                    .push(observation);
            }
        }
        if self.request.roots.len() > self.metadata.limits.nodes {
            self.graph.issues.push(issue(Problem::Limit(Limit::Nodes)));
            return;
        }
        let roots: BTreeSet<_> = self.request.roots.iter().collect();
        for root in roots {
            let result = self
                .resolve_root(root)
                .await
                .and_then(|node| self.insert(node, 0, None));
            match result {
                Ok(node) if !self.graph.roots.contains(&node) => self.graph.roots.push(node),
                Ok(_) => {}
                Err(problem) => self.graph.issues.push(Issue {
                    root: Some(root.clone()),
                    ..issue(problem)
                }),
            }
        }
        // Nodes are appended in breadth-first order. Existing artifact keys
        // close cycles and diamonds without scheduling additional work.
        let mut from = 0;
        while from < self.graph.nodes.len() {
            if self.metadata.cancel.is_cancelled() {
                return;
            }
            if Instant::now() >= self.metadata.deadline {
                self.graph.issues.push(Issue {
                    node: Some(from),
                    ..issue(Problem::Limit(Limit::Time))
                });
                return;
            }
            let node = self.graph.nodes[from].clone();
            match self.relationships(&node).await {
                Ok(relationships) => {
                    for relationship in relationships {
                        if self.graph.edges.len() == self.metadata.limits.edges {
                            self.graph.issues.push(Issue {
                                node: Some(from),
                                ..issue(Problem::Limit(Limit::Edges))
                            });
                            return;
                        }
                        self.add_edge(from, relationship).await;
                    }
                }
                Err(problem) => self.graph.issues.push(Issue {
                    node: Some(from),
                    ..issue(problem)
                }),
            }
            from += 1;
        }
        self.bind_non_required();
    }

    fn insert(
        &mut self,
        mut node: Node,
        depth: usize,
        parent: Option<EdgeId>,
    ) -> Result<NodeId, Problem> {
        if let Some(id) = self.by_file.get(&node.file) {
            return Ok(*id);
        }
        if depth > self.metadata.limits.depth {
            return Err(Problem::Limit(Limit::Depth));
        }
        if self.graph.nodes.len() == self.metadata.limits.nodes {
            return Err(Problem::Limit(Limit::Nodes));
        }
        node.depth = depth;
        node.parent = parent;
        let id = self.graph.nodes.len();
        self.by_file.insert(node.file.clone(), id);
        self.by_version
            .entry(node.version.clone())
            .or_default()
            .push(id);
        self.by_project
            .entry(node.identity.clone())
            .or_default()
            .push(id);
        self.graph.nodes.push(node);
        Ok(id)
    }

    async fn resolve_root(&mut self, root: &Selection) -> Result<Node, Problem> {
        let identity = self.identity(&root.project)?;
        let selection = self
            .preferences
            .get(&identity)
            .filter(|selected| {
                root.file.is_none()
                    && selected.project == root.project
                    && selected.version == root.version
            })
            .unwrap_or(root);
        self.resolve_selection(selection, None, None).await
    }

    async fn resolve_selection(
        &mut self,
        selection: &Selection,
        filename: Option<&str>,
        constraint: Option<&str>,
    ) -> Result<Node, Problem> {
        if selection.project.0.source() != selection.version.0.source()
            || selection
                .file
                .as_ref()
                .is_some_and(|file| file.version != selection.version)
        {
            return Err(Problem::AmbiguousIdentity);
        }
        let details = self.metadata.details(&selection.version).await?;
        if details.version.project != selection.project {
            return Err(Problem::AmbiguousIdentity);
        }
        self.check_version(&details.version)?;
        if let Some(exact) = constraint
            && details.version.version_number.as_deref() != Some(exact)
        {
            return Err(Problem::MissingVersion);
        }
        let file = choose_file(&details.files, selection.file.as_ref(), filename)?;
        if !matches!(file.download, DownloadAccess::Direct { .. })
            && selection.project.0.source() != Source::Local
        {
            return Err(Problem::FileUnavailable);
        }
        Ok(Node {
            identity: self.identity(&selection.project)?,
            project: selection.project.clone(),
            version: selection.version.clone(),
            version_number: details.version.version_number.clone(),
            file: file.id.clone(),
            filename: file.filename.clone(),
            depth: 0,
            parent: None,
        })
    }

    async fn relationships(&mut self, node: &Node) -> Result<Vec<AssessedRelationship>, Problem> {
        let details = self.metadata.details(&node.version).await?;
        let mut observations = details
            .dependencies
            .iter()
            .cloned()
            .map(|declaration| {
                DependencyObservation::from_provider(&node.project, &node.version, declaration)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(Problem::Provider)?;
        let applicable = |observation: &DependencyObservation| {
            let in_scope = match &observation.origin.artifact {
                None => true,
                Some(Artifact::Version(version)) => version == &node.version,
                Some(Artifact::File(file)) => file == &node.file,
            };
            in_scope && applies(&observation.context, self.request)
        };
        observations.retain(applicable);
        if let Some(extras) = self.observations.get(&node.project) {
            for observation in extras
                .iter()
                .copied()
                .filter(|observation| applicable(observation))
            {
                if observations.len() == MAX_OBSERVATIONS_PER_NODE {
                    return Err(Problem::Limit(Limit::Payload));
                }
                observations.push(observation.clone());
            }
        }
        Ok(evaluate_for_resolution(&observations))
    }

    async fn add_edge(&mut self, from: NodeId, relationship: AssessedRelationship) {
        let role = role(&relationship);
        let id = self.graph.edges.len();
        let depth = self.graph.nodes[from].depth + 1;
        let bound = match role {
            EdgeRole::Required => self
                .resolve_target(&relationship)
                .await
                .and_then(|node| self.insert(node, depth, Some(id)))
                .map(Some),
            EdgeRole::Uncertain => Err(
                if relationship.kind_status == EvidenceStatus::Contradictory {
                    Problem::ConflictingEvidence
                } else if matches!(relationship.kind, RelationKind::Unknown(_)) {
                    Problem::UnknownRelationKind
                } else if relationship.identity_reason.as_deref() == Some("ambiguous_title") {
                    Problem::AmbiguousIdentity
                } else {
                    Problem::UnresolvedTarget
                },
            ),
            _ => Ok(None),
        };
        let to = bound.unwrap_or_else(|problem| {
            self.graph.issues.push(Issue {
                node: Some(from),
                edge: Some(id),
                ..issue(problem)
            });
            None
        });
        self.graph.edges.push(Edge {
            from,
            to,
            role,
            relationship,
        });
    }

    async fn resolve_target(&mut self, row: &AssessedRelationship) -> Result<Node, Problem> {
        let target = &row.target;
        let constraint = exact_constraint(&row.context)?;
        let filename = target.filename.as_deref();
        if let Some(artifact) = &target.artifact {
            let (version, file) = match artifact {
                Artifact::Version(version) => (version, None),
                Artifact::File(file) => (&file.version, Some(file.clone())),
            };
            let project = match &target.project {
                Some(project) => project.clone(),
                None => self
                    .metadata
                    .details(version)
                    .await?
                    .version
                    .project
                    .clone(),
            };
            if let Some(node) = self.reusable_target(&project, target, constraint).await? {
                return Ok(node);
            }
            return self
                .resolve_selection(
                    &Selection {
                        project,
                        version: version.clone(),
                        file,
                    },
                    filename,
                    constraint,
                )
                .await;
        }
        let project = target.project.as_ref().ok_or(Problem::UnresolvedTarget)?;
        if let Some(node) = self.reusable_target(project, target, constraint).await? {
            return Ok(node);
        }
        let versions = self.metadata.versions(project).await?;
        let mut failure = Problem::MissingVersion;
        for version in versions.iter() {
            if constraint.is_some_and(|exact| version.version_number.as_deref() != Some(exact)) {
                continue;
            }
            if let Err(problem) = self.check_version(version) {
                if failure == Problem::MissingVersion {
                    failure = problem;
                }
                continue;
            }
            let selection = Selection {
                project: project.clone(),
                version: version.id.clone(),
                file: None,
            };
            match self
                .resolve_selection(&selection, filename, constraint)
                .await
            {
                Err(problem @ (Problem::MissingFile | Problem::FileUnavailable)) => {
                    if !matches!(failure, Problem::MissingFile | Problem::FileUnavailable) {
                        failure = problem;
                    }
                }
                result => return result,
            }
        }
        Err(failure)
    }

    async fn reusable_target(
        &mut self,
        project: &ProjectId,
        target: &RelationTarget,
        constraint: Option<&str>,
    ) -> Result<Option<Node>, Problem> {
        let identity = self.identity(project)?;
        if let Some(preferred) = self.preferences.get(&identity) {
            let candidate = self.resolve_selection(preferred, None, None).await?;
            if self.matches(&candidate, target, constraint)? {
                return Ok(Some(candidate));
            }
        }
        for &id in self.target_nodes(target)? {
            let node = &self.graph.nodes[id];
            if self.matches(node, target, constraint)? {
                return Ok(Some(node.clone()));
            }
        }
        Ok(None)
    }

    fn check_version(&self, version: &Version) -> Result<(), Problem> {
        let game = version
            .game_versions
            .as_ref()
            .map(|supported| supported.contains(&self.request.game_version));
        let loader = version
            .loaders
            .as_ref()
            .map(|supported| supported.contains(&self.request.loader));
        match (game, loader) {
            (Some(false), _) => Err(Problem::GameVersionMismatch),
            (_, Some(false)) => Err(Problem::LoaderMismatch),
            (Some(true), Some(true)) => Ok(()),
            _ => Err(Problem::UnknownCompatibility),
        }
    }

    fn matches(
        &self,
        node: &Node,
        target: &RelationTarget,
        constraint: Option<&str>,
    ) -> Result<bool, Problem> {
        if let Some(project) = &target.project {
            let exact =
                target.artifact.is_some() || target.filename.is_some() || constraint.is_some();
            if if exact {
                node.project != *project
            } else {
                node.identity != self.identity(project)?
            } {
                return Ok(false);
            }
        } else if target.artifact.is_none() {
            return Ok(false);
        }
        let artifact_matches = match &target.artifact {
            None => true,
            Some(Artifact::Version(version)) => node.version == *version,
            Some(Artifact::File(file)) => node.file == *file,
        };
        Ok(artifact_matches
            && target
                .filename
                .as_ref()
                .is_none_or(|filename| node.filename == *filename)
            && constraint.is_none_or(|exact| node.version_number.as_deref() == Some(exact)))
    }

    fn target_nodes(&self, target: &RelationTarget) -> Result<&[NodeId], Problem> {
        Ok(match &target.artifact {
            Some(Artifact::File(file)) => self
                .by_file
                .get(file)
                .map(std::slice::from_ref)
                .unwrap_or_default(),
            Some(Artifact::Version(version)) => self
                .by_version
                .get(version)
                .map(Vec::as_slice)
                .unwrap_or_default(),
            None => match &target.project {
                Some(project) => self
                    .by_project
                    .get(&self.identity(project)?)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                None => &[],
            },
        })
    }

    fn bind_non_required(&mut self) {
        for id in 0..self.graph.edges.len() {
            let edge = &self.graph.edges[id];
            if !matches!(edge.role, EdgeRole::Incompatible | EdgeRole::Advisory) {
                continue;
            }
            let row = &edge.relationship;
            let constraint = exact_constraint(&row.context);
            if self.metadata.cancel.is_cancelled() {
                return;
            }
            if Instant::now() >= self.metadata.deadline {
                self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                return;
            }
            let candidates = self.target_nodes(&row.target);
            let mut bound = None;
            let mut problem = candidates
                .as_ref()
                .err()
                .cloned()
                .filter(|_| edge.role == EdgeRole::Incompatible);
            for &target in candidates.unwrap_or_default() {
                let node = &self.graph.nodes[target];
                // A raw constraint only needs interpretation if its target is present.
                match self.matches(node, &row.target, constraint.clone().unwrap_or(None)) {
                    Ok(true) => {
                        bound.get_or_insert(target);
                        problem = match (&constraint, edge.role) {
                            (Err(problem), EdgeRole::Incompatible) => Some(problem.clone()),
                            (Ok(_), EdgeRole::Incompatible) => {
                                Some(Problem::Incompatible { target })
                            }
                            _ => None,
                        };
                        break;
                    }
                    Err(error) if edge.role == EdgeRole::Incompatible => {
                        problem = Some(error);
                        break;
                    }
                    _ => {}
                }
            }
            let from = edge.from;
            if constraint.is_ok() {
                self.graph.edges[id].to = bound;
            }
            if let Some(problem) = problem {
                self.graph.issues.push(Issue {
                    node: Some(from),
                    edge: Some(id),
                    ..issue(problem)
                });
            }
        }
    }

    /// Keep disjoint artifacts in the graph for explanation. If an observed
    /// artifact satisfies every bound incoming constraint, replay with that
    /// selection so dependencies of discarded versions cannot leak.
    fn reconcile(&mut self) -> BTreeMap<ProjectIdentity, Selection> {
        let mut incoming = BTreeMap::<ProjectIdentity, Vec<EdgeId>>::new();
        let mut roots_by_identity = BTreeMap::<ProjectIdentity, Vec<&Selection>>::new();
        for root in self.request.roots.iter().take(self.metadata.limits.nodes) {
            if let Ok(identity) = self.identity(&root.project) {
                roots_by_identity.entry(identity).or_default().push(root);
            }
        }
        for (id, edge) in self.graph.edges.iter().enumerate() {
            if let (EdgeRole::Required, Some(node)) = (edge.role, edge.to) {
                let identity = &self.graph.nodes[node].identity;
                if self.by_project[identity].len() > 1 {
                    incoming.entry(identity.clone()).or_default().push(id);
                }
            }
        }
        let mut preferences = BTreeMap::new();
        for entry in &self.graph.issues {
            if !matches!(
                entry.problem,
                Problem::AmbiguousFile
                    | Problem::MissingFile
                    | Problem::FileUnavailable
                    | Problem::MissingVersion
                    | Problem::IncompleteVersionList
                    | Problem::Provider(SourceError::Unavailable | SourceError::Timeout)
            ) {
                continue;
            }
            if let Some(root) = &entry.root
                && root.file.is_none()
                && let Some(nodes) = self.by_version.get(&root.version)
                && let Some(node) = nodes
                    .iter()
                    .map(|id| &self.graph.nodes[*id])
                    .find(|node| node.project == root.project)
            {
                preferences
                    .entry(node.identity.clone())
                    .or_insert_with(|| selection_for(node));
                continue;
            }
            let Some(edge) = entry.edge.map(|id| &self.graph.edges[id]) else {
                continue;
            };
            let row = &edge.relationship;
            let Ok(constraint) = exact_constraint(&row.context) else {
                continue;
            };
            for &id in self.target_nodes(&row.target).unwrap_or_default() {
                let node = &self.graph.nodes[id];
                if self.matches(node, &row.target, constraint) == Ok(true) {
                    preferences
                        .entry(node.identity.clone())
                        .or_insert_with(|| selection_for(node));
                    break;
                }
            }
        }
        for (identity, nodes) in self.by_project.iter().filter(|(_, nodes)| nodes.len() > 1) {
            if self.metadata.cancel.is_cancelled() {
                return BTreeMap::new();
            }
            if Instant::now() >= self.metadata.deadline {
                self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                return BTreeMap::new();
            }
            let edges = incoming.remove(identity).unwrap_or_default();
            let roots = roots_by_identity.remove(identity).unwrap_or_default();
            let common = nodes.iter().find(|id| {
                let node = &self.graph.nodes[**id];
                roots.iter().all(|root| {
                    root.project == node.project
                        && root.version == node.version
                        && root.file.as_ref().is_none_or(|file| *file == node.file)
                }) && edges.iter().all(|edge| {
                    let row = &self.graph.edges[*edge].relationship;
                    exact_constraint(&row.context).is_ok_and(|constraint| {
                        self.matches(node, &row.target, constraint) == Ok(true)
                    })
                })
            });
            if let Some(id) = common {
                let node = &self.graph.nodes[*id];
                preferences.insert(identity.clone(), selection_for(node));
            }
            self.graph.issues.push(issue(Problem::VersionConflict {
                nodes: nodes.clone(),
                edges,
            }));
        }
        preferences
    }
}

fn matching_identities(groups: &[Membership]) -> BTreeMap<&ProjectId, Option<CanonicalProjectId>> {
    let mut identities = BTreeMap::new();
    for group in groups {
        for project in group.projects() {
            let id = group.canonical_for(project);
            identities
                .entry(project)
                .and_modify(|previous| {
                    if *previous != id {
                        *previous = None;
                    }
                })
                .or_insert(id);
        }
    }
    identities
}

fn selection_for(node: &Node) -> Selection {
    Selection {
        project: node.project.clone(),
        version: node.version.clone(),
        file: Some(node.file.clone()),
    }
}

fn applies(context: &RelationContext, request: &ResolveRequest<'_>) -> bool {
    context
        .game_versions
        .as_ref()
        .is_none_or(|versions| versions.contains(&request.game_version))
        && context
            .loaders
            .as_ref()
            .is_none_or(|loaders| loaders.contains(&request.loader))
}

fn role(row: &AssessedRelationship) -> EdgeRole {
    use EvidenceStatus::{Confirmed, Contradictory, Declared};
    if row.kind_status == Confirmed {
        return match row.kind {
            RelationKind::Required => EdgeRole::Required,
            RelationKind::Incompatible => EdgeRole::Incompatible,
            _ => EdgeRole::Advisory,
        };
    }
    let structural = row.evidence.iter().any(|evidence| {
        matches!(
            evidence.source,
            EvidenceSource::OfficialApi
                | EvidenceSource::FileMetadata
                | EvidenceSource::LocalDescriptor
                | EvidenceSource::UserConfirmation
        )
    });
    if structural && matches!(row.existence, Declared | Confirmed | Contradictory) {
        match row.kind {
            RelationKind::Required | RelationKind::Incompatible | RelationKind::Unknown(_) => {
                EdgeRole::Uncertain
            }
            _ => EdgeRole::Advisory,
        }
    } else {
        EdgeRole::Inferred
    }
}

fn exact_constraint(context: &RelationContext) -> Result<Option<&str>, Problem> {
    let Some(raw) = &context.version_constraint else {
        return Ok(None);
    };
    literal_version_constraint(raw)
        .map(Some)
        .ok_or(Problem::UnsupportedConstraint)
}

fn choose_file<'a>(
    files: &'a [File],
    file: Option<&FileId>,
    filename: Option<&str>,
) -> Result<&'a File, Problem> {
    let mut matching = files.iter().filter(|candidate| {
        file.is_none_or(|id| candidate.id == *id)
            && filename.is_none_or(|name| candidate.filename == name)
    });
    let first = matching.next().ok_or(Problem::MissingFile)?;
    let Some(second) = matching.next() else {
        return Ok(first);
    };
    let mut primary = [first, second]
        .into_iter()
        .chain(matching)
        .filter(|file| file.primary == Some(true));
    match (primary.next(), primary.next()) {
        (Some(file), None) => Ok(file),
        _ => Err(Problem::AmbiguousFile),
    }
}
