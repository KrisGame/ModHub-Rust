//! Bounded metadata resolution for a caller-owned revision. All observations
//! and provider snapshots are held in memory for this operation.

mod alternatives;
mod compatibility;
mod freshness;
mod metadata;
mod policy;
pub mod preview;
mod reconcile;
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
    compatibility::{
        Environment, GraphAssessment, Inputs, State, Subject,
        versions::{Syntax, Verdict},
    },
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
use policy::PolicyContext;

const MAX_EXTRA_OBSERVATIONS: usize = 4_096;
const MAX_MEMBERSHIPS: usize = 1_024;
const MAX_OPERATIONS: usize = 2;

#[derive(Clone, Copy)]
struct VersionRequirement<'a> {
    raw: &'a str,
    syntax: Syntax,
}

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

#[derive(Clone)]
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
    pub compatibility: Option<GraphAssessment>,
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
        self.run(request, None, cancel, false, |result, _, _| result)
            .await
    }

    pub async fn resolve_compatible(
        &self,
        request: ResolveRequest<'_>,
        inputs: &Inputs<'_>,
        cancel: CancellationToken,
    ) -> Result<Resolution, SourceError> {
        self.run(request, Some(inputs), cancel, false, |result, _, _| result)
            .await
    }

    async fn run<T>(
        &self,
        request: ResolveRequest<'_>,
        inputs: Option<&Inputs<'_>>,
        cancel: CancellationToken,
        retain_file_provenance: bool,
        project: impl FnOnce(Resolution, &Metadata<'_>, Option<&Environment>) -> T,
    ) -> Result<T, SourceError> {
        if request.roots.is_empty() {
            return Err(SourceError::InvalidRequest);
        }
        let all_roots;
        let request = if let Some(inputs) = inputs {
            if request.roots.len().saturating_add(inputs.installed.len()) > self.limits.nodes
                || !compatibility::bounded_inputs(inputs)
                || inputs.installed.iter().any(|entry| entry.file.is_none())
            {
                return Err(SourceError::InvalidRequest);
            }
            all_roots = [request.roots, inputs.installed].concat();
            ResolveRequest {
                roots: &all_roots,
                ..request
            }
        } else {
            request
        };
        let environment = inputs.map(|inputs| Environment {
            game_version: request.game_version.clone(),
            loader: request.loader.clone(),
            loader_version: inputs.loader_version.clone(),
            java_version: inputs.java_version.clone(),
            side: inputs.side,
        });
        let context = inputs.zip(environment.as_ref());
        if request.roots.is_empty() || request.memberships.len() > MAX_MEMBERSHIPS {
            return Err(SourceError::InvalidRequest);
        }
        with_cancellation(&cancel, async {
            let _slot = self
                .operations
                .acquire()
                .await
                .expect("resolver owns semaphore");
            let mut metadata = Metadata::new(
                &self.providers,
                self.limits,
                cancel.child_token(),
                retain_file_provenance,
            );
            let resolution = self
                .solve(&request, context, &mut metadata, None, self.limits.passes)
                .await?;
            let result = project(resolution, &metadata, environment.as_ref());
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            Ok(result)
        })
        .await
    }

    async fn solve(
        &self,
        request: &ResolveRequest<'_>,
        context: Option<(&Inputs<'_>, &Environment)>,
        metadata: &mut Metadata<'_>,
        policy: Option<PolicyContext<'_>>,
        max_passes: usize,
    ) -> Result<Resolution, SourceError> {
        let mut preferences = BTreeMap::new();
        let first_pass = metadata.stats.passes;
        let mut tried = BTreeMap::new();
        let graph = loop {
            metadata.stats.passes += 1;
            let mut pass = Pass::new(request, metadata, &preferences, context, policy);
            pass.build().await;
            let next = if context.is_some() {
                pass.reconcile_compatibility(&mut tried).await
            } else {
                pass.reconcile()
            };
            let mut graph = pass.graph;
            if next.is_empty() || (context.is_some() && next == preferences) {
                break graph;
            }
            if metadata.stats.passes - first_pass == max_passes
                || next
                    .iter()
                    .all(|(key, value)| preferences.get(key) == Some(value))
            {
                graph.issues.push(issue(Problem::Limit(Limit::Passes)));
                break graph;
            }
            if context.is_some() {
                preferences = next;
            } else {
                preferences.extend(next);
            }
        };
        let mut graph = graph;
        graph.detect_cycles();
        metadata.stats.depth = graph.nodes.iter().map(|node| node.depth).max().unwrap_or(0);
        if metadata.cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        if graph
            .issues
            .iter()
            .any(|issue| issue.problem == Problem::Provider(SourceError::Cancelled))
        {
            return Err(SourceError::Cancelled);
        }
        let compatibility = context.map(|(inputs, environment)| {
            let mut report = super::compatibility::assess_graph(&graph, environment, inputs);
            for (id, node) in graph.nodes.iter().enumerate() {
                if let Some(version) = metadata.cached_version(&node.version) {
                    let version = compatibility::version_assessment(version, inputs, environment);
                    report.include_version(id, version);
                }
            }
            report
        });
        Ok(Resolution {
            revision: request.revision,
            game_version: request.game_version.clone(),
            loader: request.loader.clone(),
            graph,
            stats: metadata.stats.clone(),
            compatibility,
        })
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
    preferred_versions: BTreeSet<crate::providers::VersionId>,
    installed_files: BTreeSet<(&'a ProjectId, &'a FileId)>,
    installed_file_ids: BTreeSet<&'a FileId>,
    installed_versions: BTreeSet<(&'a ProjectId, &'a crate::providers::VersionId)>,
    context: Option<(&'a Inputs<'a>, &'a Environment)>,
    policy: Option<PolicyContext<'a>>,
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
        context: Option<(&'a Inputs<'a>, &'a Environment)>,
        policy: Option<PolicyContext<'a>>,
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
            preferred_versions: context
                .into_iter()
                .flat_map(|(inputs, environment)| {
                    inputs.metadata.iter().filter_map(|(subject, records)| {
                        if let Subject::File(file) = subject
                            && super::compatibility::assess(subject.clone(), environment, records)
                                .state
                                == State::CompatibleMetadata
                        {
                            Some(file.version.clone())
                        } else {
                            None
                        }
                    })
                })
                .collect(),
            installed_files: context
                .into_iter()
                .flat_map(|(inputs, _)| {
                    inputs
                        .installed
                        .iter()
                        .filter_map(|entry| entry.file.as_ref().map(|file| (&entry.project, file)))
                })
                .collect(),
            installed_file_ids: context
                .into_iter()
                .flat_map(|(inputs, _)| {
                    inputs
                        .installed
                        .iter()
                        .filter_map(|entry| entry.file.as_ref())
                })
                .collect(),
            installed_versions: context
                .into_iter()
                .flat_map(|(inputs, _)| {
                    inputs
                        .installed
                        .iter()
                        .map(|entry| (&entry.project, &entry.version))
                })
                .collect(),
            context,
            policy,
        }
    }

    pub(super) fn is_installed_file(&self, project: &ProjectId, file: &FileId) -> bool {
        self.installed_files.contains(&(project, file))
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
        if let Some(policy) = self.policy {
            for selected in policy.choices {
                if !self
                    .graph
                    .edges
                    .iter()
                    .any(|edge| edge.selected_by_user && selected.matches(&edge.relationship))
                {
                    self.graph
                        .issues
                        .push(issue(Problem::UnresolvedRelationshipSelection));
                }
            }
        }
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
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<Node, Problem> {
        if selection.project.0.source() != selection.version.0.source()
            || selection
                .file
                .as_ref()
                .is_some_and(|file| file.version != selection.version)
        {
            return Err(Problem::AmbiguousIdentity);
        }
        self.check_source_policy(selection.project.0.source())?;
        let details = self.metadata.details(&selection.version).await?;
        if details.version.project != selection.project {
            return Err(Problem::AmbiguousIdentity);
        }
        let may_match_installed = match &selection.file {
            Some(file) => self.is_installed_file(&selection.project, file),
            None => self
                .installed_versions
                .contains(&(&selection.project, &selection.version)),
        };
        if !may_match_installed {
            self.check_policy(&details.version)?;
        }
        if self.context.is_some() {
            self.check_version_compatibility(&details.version)?;
        } else {
            self.check_version(&details.version)?;
        }
        self.check_constraint(&details.version, constraint)?;
        let file = if self.context.is_some() {
            self.choose_compatible_file(&details.files, selection.file.as_ref(), filename)?
        } else {
            choose_file(&details.files, selection.file.as_ref(), filename)?
        };
        if may_match_installed && !self.is_installed_file(&selection.project, &file.id) {
            self.check_policy(&details.version)?;
        }
        if !self.has_download_route(file)
            && selection.project.0.source() != Source::Local
            && !self.is_installed_file(&selection.project, &file.id)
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
            in_scope
                && applies(&observation.context, self.request)
                && self.context.is_none_or(|(_, environment)| {
                    observation.context.sides.as_ref().is_none_or(|sides| {
                        sides.is_empty()
                            || environment.side.is_none_or(|side| sides.contains(&side))
                    })
                })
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
        let mut role = role(&relationship);
        let side_unknown = self.context.is_some_and(|(_, environment)| {
            relationship.context.sides.as_ref().is_some_and(|sides| {
                sides.is_empty() || (sides.len() == 1 && environment.side.is_none())
            })
        });
        if side_unknown && matches!(role, EdgeRole::Required | EdgeRole::Incompatible) {
            role = EdgeRole::Uncertain;
        }
        let selected_by_user = self.policy.is_some_and(|policy| {
            policy::selectable(&relationship, role)
                && policy
                    .choices
                    .iter()
                    .any(|choice| choice.matches(&relationship))
        });
        let id = self.graph.edges.len();
        if self.check_runtime_dependency(from, id, &relationship, side_unknown) {
            self.graph.edges.push(Edge {
                from,
                to: None,
                role: EdgeRole::Runtime,
                selected_by_user: false,
                relationship,
            });
            return;
        }
        let depth = self.graph.nodes[from].depth + 1;
        let bound = match role {
            _ if selected_by_user && side_unknown => Err(Problem::UnknownDependencySide),
            _ if role == EdgeRole::Required || selected_by_user => self
                .resolve_target(&relationship)
                .await
                .and_then(|node| self.insert(node, depth, Some(id)))
                .map(Some),
            EdgeRole::Uncertain => Err(if side_unknown {
                Problem::UnknownDependencySide
            } else if relationship.kind_status == EvidenceStatus::Contradictory {
                Problem::ConflictingEvidence
            } else if matches!(relationship.kind, RelationKind::Unknown(_)) {
                Problem::UnknownRelationKind
            } else if relationship.identity_reason.as_deref() == Some("ambiguous_title") {
                Problem::AmbiguousIdentity
            } else {
                Problem::UnresolvedTarget
            }),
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
            selected_by_user,
            relationship,
        });
    }

    async fn resolve_target(&mut self, row: &AssessedRelationship) -> Result<Node, Problem> {
        let target = &row.target;
        let constraint = self.constraint(&row.context)?;
        let filename = target.filename.as_deref();
        if self.context.is_some()
            && let Some(candidate) = self.pinned_target(target, constraint).await?
        {
            return Ok(candidate);
        }
        if let Some(artifact) = &target.artifact {
            let (version, file) = match artifact {
                Artifact::Version(version) => (version, None),
                Artifact::File(file) => (&file.version, Some(file.clone())),
            };
            let project = match &target.project {
                Some(project) => project.clone(),
                None => {
                    self.check_source_policy(version.0.source())?;
                    self.metadata
                        .details(version)
                        .await?
                        .version
                        .project
                        .clone()
                }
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
        if self.policy.is_some() {
            return self
                .resolve_policy_target(project, target, constraint)
                .await;
        }
        let versions = self.metadata.versions(project).await?;
        let mut failure = Problem::MissingVersion;
        let candidates = if self.context.is_some() {
            let (mut verified, other): (Vec<_>, Vec<_>) = versions
                .iter()
                .partition(|v| self.preferred_versions.contains(&v.id));
            verified.extend(other);
            verified
        } else {
            versions.iter().collect()
        };
        let mut fallback = None;
        for version in candidates {
            if fallback.is_some() && !self.preferred_versions.contains(&version.id) {
                break;
            }
            let preliminary = self.check_constraint(version, constraint).and_then(|()| {
                if self.context.is_some() {
                    self.check_version_compatibility(version)
                } else {
                    self.check_version(version)
                }
            });
            if let Err(problem) = preliminary {
                if failure == Problem::MissingVersion
                    || matches!(
                        (&failure, &problem),
                        (
                            Problem::VersionConstraint {
                                verdict: Verdict::Mismatch,
                                ..
                            },
                            Problem::VersionConstraint {
                                verdict: Verdict::Unsupported | Verdict::MissingVersion,
                                ..
                            }
                        )
                    )
                {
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
                Ok(node)
                    if self.preferred_versions.contains(&version.id)
                        && self.file_assessment(&node.file).state != State::CompatibleMetadata =>
                {
                    fallback.get_or_insert(node);
                }
                Err(problem @ (Problem::MissingFile | Problem::FileUnavailable)) => {
                    if !matches!(failure, Problem::MissingFile | Problem::FileUnavailable) {
                        failure = problem;
                    }
                }
                Err(
                    problem @ (Problem::ArtifactCompatibility(_)
                    | Problem::VersionConstraint { .. }),
                ) if self.context.is_some() => {
                    if failure == Problem::MissingVersion
                        || matches!(failure, Problem::VersionConstraint { .. })
                    {
                        failure = problem;
                    }
                }
                result => return result,
            }
        }
        fallback.ok_or(failure)
    }

    async fn reusable_target(
        &mut self,
        project: &ProjectId,
        target: &RelationTarget,
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<Option<Node>, Problem> {
        let identity = self.identity(project)?;
        if let Some(forced) = self.policy.and_then(|policy| policy.forced)
            && forced.0 == &identity
        {
            let node = self.resolve_selection(forced.1, None, None).await?;
            return if self.matches(&node, target, constraint)? {
                Ok(Some(node))
            } else {
                Err(Problem::UnresolvedTarget)
            };
        }
        if let Some(preferred) = self.preferences.get(&identity)
            && let Ok(candidate) = self.resolve_selection(preferred, None, None).await
            && self.matches(&candidate, target, constraint)?
        {
            return Ok(Some(candidate));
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
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<bool, Problem> {
        if let Some(project) = &target.project {
            let exact = target.artifact.is_some()
                || target.filename.is_some()
                || constraint.is_some()
                || self
                    .policy
                    .is_some_and(|policy| !policy.settings.allow_source_alternatives);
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
            && self.constraint_verdict(constraint, node.version_number.as_deref())
                == Verdict::Match)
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
        if self.context.is_some() {
            self.bind_compatibility_edges();
            return;
        }
        for id in 0..self.graph.edges.len() {
            let edge = &self.graph.edges[id];
            if !matches!(edge.role, EdgeRole::Incompatible | EdgeRole::Advisory) {
                continue;
            }
            let row = &edge.relationship;
            let constraint = self.constraint(&row.context);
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
            let Ok(constraint) = self.constraint(&row.context) else {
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
                    self.constraint(&row.context).is_ok_and(|constraint| {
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
