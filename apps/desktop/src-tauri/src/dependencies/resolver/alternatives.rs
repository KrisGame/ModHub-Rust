//! One-change alternatives. Each reported result has passed a fresh, complete
//! graph resolution against the same operation-scoped provider snapshots.

use super::{
    policy::{ManualReason, RelationshipChoice, manual_route},
    *,
};

const MAX_CANDIDATES: usize = 12;
const MAX_EXTRA_PASSES: usize = 16;
const MAX_RESULTS: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlternativeChange {
    ReplaceRoot {
        from: Selection,
        to: Selection,
    },
    SelectDependency {
        from: Option<Selection>,
        to: Selection,
    },
    OmitRelationship(RelationshipChoice),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManualDownload {
    pub file: FileId,
    pub official_url: String,
    pub reason: ManualReason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Alternative {
    pub change: AlternativeChange,
    /// Issues from the original graph which prompted this change.
    pub resolves: Vec<Issue>,
    pub files: Vec<Selection>,
    pub manual_downloads: Vec<ManualDownload>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AlternativeSearch {
    pub checked: usize,
    /// Metadata refusals, uncertainty and exhausted limits from the search.
    pub incomplete: Vec<Problem>,
}

impl AlternativeSearch {
    fn record(&mut self, problem: Problem) {
        if !self.incomplete.contains(&problem) {
            self.incomplete.push(problem);
        }
    }

    fn exhausted(&mut self, metadata: &Metadata<'_>, first_pass: usize, found: usize) -> bool {
        let limit = if Instant::now() >= metadata.deadline {
            Limit::Time
        } else if metadata.stats.requests >= metadata.limits.requests {
            Limit::Requests
        } else if metadata.stats.passes - first_pass >= MAX_EXTRA_PASSES
            || self.checked >= MAX_CANDIDATES
            || found >= MAX_RESULTS
        {
            Limit::Alternatives
        } else {
            return false;
        };
        self.record(Problem::Limit(limit));
        true
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Seed {
    Root(Selection),
    Dependency {
        project: ProjectId,
        original: Option<Selection>,
    },
    Omit(RelationshipChoice),
}

fn seed_nodes(
    seeds: &mut BTreeMap<Seed, Vec<usize>>,
    graph: &DependencyGraph,
    id: NodeId,
    cause: usize,
    roots: &[Selection],
) {
    let path = graph.path_to(id).expect("known node");
    for id in std::iter::once(id).chain(path.iter().map(|&edge| graph.edges[edge].from)) {
        let node = &graph.nodes[id];
        if graph.roots.contains(&id) {
            for root in roots.iter().filter(|root| {
                root.project == node.project
                    && root.version == node.version
                    && root.file.as_ref().is_none_or(|file| file == &node.file)
            }) {
                seeds
                    .entry(Seed::Root(root.clone()))
                    .or_default()
                    .push(cause);
            }
        } else {
            seeds
                .entry(Seed::Dependency {
                    project: node.project.clone(),
                    original: Some(selection_for(node)),
                })
                .or_default()
                .push(cause);
        }
    }
}

fn collect_seeds(
    graph: &DependencyGraph,
    issues: &[Issue],
    roots: &[Selection],
    choices: &BTreeSet<preview::RelationshipChoice>,
) -> BTreeMap<Seed, Vec<usize>> {
    let mut seeds = BTreeMap::<Seed, Vec<usize>>::new();
    for (cause, entry) in issues.iter().enumerate() {
        let mut edges = entry.edge.into_iter().collect::<Vec<_>>();
        let mut nodes = entry.node.into_iter().collect::<Vec<_>>();
        match &entry.problem {
            Problem::Limit(_) | Problem::Provider(SourceError::Cancelled) => continue,
            Problem::VersionConflict {
                nodes: conflicting,
                edges: incoming,
            } => {
                nodes.extend(conflicting);
                edges.extend(incoming);
            }
            Problem::DuplicateModId {
                nodes: duplicates, ..
            } => nodes.extend(duplicates),
            Problem::Incompatible { target } | Problem::OptionalConstraint { target, .. } => {
                nodes.push(*target);
            }
            _ => {}
        }
        if let Some(root) = &entry.root {
            seeds
                .entry(Seed::Root(root.clone()))
                .or_default()
                .push(cause);
        }
        for edge in edges {
            let edge = &graph.edges[edge];
            nodes.push(edge.from);
            if let Some(to) = edge.to {
                nodes.push(to);
            } else if edge.relationship.target.artifact.is_none()
                && let Some(project) = &edge.relationship.target.project
            {
                seeds
                    .entry(Seed::Dependency {
                        project: project.clone(),
                        original: None,
                    })
                    .or_default()
                    .push(cause);
            }
        }
        for id in nodes {
            seed_nodes(&mut seeds, graph, id, cause, roots);
        }
        // A shared dependency may have multiple parents. Replay verifies that
        // dropping a relation actually removes every conflicting path.
        for choice in choices {
            seeds
                .entry(Seed::Omit(choice.clone()))
                .or_default()
                .push(cause);
        }
    }
    seeds
}

struct Search<'a, 'r, 'p> {
    resolver: &'a Resolver<'p>,
    request: &'a ResolveRequest<'r>,
    context: (&'a Inputs<'a>, &'a Environment),
    metadata: &'a mut Metadata<'p>,
    baseline: &'a Resolution,
    policy: PolicyContext<'a>,
    first_pass: usize,
    results: Vec<Alternative>,
    report: AlternativeSearch,
}

pub(super) async fn search<'p>(
    resolver: &Resolver<'p>,
    request: &ResolveRequest<'_>,
    context: (&Inputs<'_>, &Environment),
    metadata: &mut Metadata<'p>,
    baseline: &Resolution,
    policy: PolicyContext<'_>,
) -> Result<(Vec<Alternative>, AlternativeSearch), SourceError> {
    let first_pass = metadata.stats.passes;
    let mut search = Search {
        resolver,
        request,
        context,
        metadata,
        baseline,
        policy,
        first_pass,
        results: Vec::new(),
        report: AlternativeSearch::default(),
    };
    let issues: Vec<Issue> = match &baseline.compatibility {
        Some(report) => report
            .findings
            .iter()
            .map(|finding| finding.issue.clone())
            .collect(),
        None => baseline.graph.issues.clone(),
    };
    for issue in &issues {
        if matches!(
            issue.problem,
            Problem::Limit(_) | Problem::Provider(_) | Problem::IncompleteVersionList
        ) {
            search.report.record(issue.problem.clone());
        }
    }
    for (seed, causes) in collect_seeds(&baseline.graph, &issues, request.roots, policy.choices) {
        if search.stop()? {
            break;
        }
        let resolves: Vec<_> = causes
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|cause| issues[cause].clone())
            .collect();
        if let Seed::Omit(choice) = seed {
            search
                .verify(AlternativeChange::OmitRelationship(choice), &resolves)
                .await?;
        } else {
            search.replacements(seed, &resolves).await?;
        }
    }
    Ok((search.results, search.report))
}

impl Search<'_, '_, '_> {
    fn stop(&mut self) -> Result<bool, SourceError> {
        if self.metadata.cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        Ok(self
            .report
            .exhausted(self.metadata, self.first_pass, self.results.len()))
    }

    fn record_failure(&mut self, problem: Problem) -> Result<(), SourceError> {
        match problem {
            Problem::Provider(SourceError::Cancelled) => Err(SourceError::Cancelled),
            Problem::Limit(_)
            | Problem::Provider(_)
            | Problem::IncompleteVersionList
            | Problem::UnknownCompatibility
            | Problem::DownloadAccessUnknown
            | Problem::UnsupportedConstraint
            | Problem::AmbiguousIdentity
            | Problem::ConflictingEvidence
            | Problem::UnknownDependencySide
            | Problem::UnknownRelationKind
            | Problem::VersionConstraint {
                verdict: Verdict::Unsupported | Verdict::MissingVersion,
                ..
            }
            | Problem::RuntimeConstraint {
                verdict: Verdict::Unsupported | Verdict::MissingVersion,
                ..
            } => {
                self.report.record(problem);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn replacements(&mut self, seed: Seed, resolves: &[Issue]) -> Result<(), SourceError> {
        let (project, original) = match &seed {
            Seed::Root(root) => (&root.project, Some(root)),
            Seed::Dependency { project, original } => (project, original.as_ref()),
            Seed::Omit(_) => unreachable!("omissions are handled separately"),
        };
        let settings = self.policy.settings;
        let identities = matching_identities(self.request.memberships);
        let mut projects = vec![project];
        if settings.allow_source_alternatives
            && let Some(Some(id)) = identities.get(project)
        {
            projects.extend(identities.iter().filter_map(|(&member, canonical)| {
                (member != project && *canonical == Some(*id)).then_some(member)
            }));
        }
        projects.sort_by_key(|candidate| {
            (
                settings
                    .preferred_source
                    .is_some_and(|source| candidate.0.source() != source),
                *candidate != project,
            )
        });
        for project in projects
            .into_iter()
            .filter(|project| settings.permits(project.0.source()))
        {
            let versions = match self.metadata.versions(project).await {
                Ok(versions) => versions,
                Err(problem @ Problem::Limit(_)) => {
                    self.record_failure(problem)?;
                    return Ok(());
                }
                Err(problem) => {
                    self.record_failure(problem)?;
                    continue;
                }
            };
            for version in versions.iter() {
                if settings.check(version).is_err()
                    || compatibility::version_assessment(version, self.context.0, self.context.1)
                        .state
                        == State::Incompatible
                {
                    continue;
                }
                if self.stop()? {
                    return Ok(());
                }
                let details = match self.metadata.details(&version.id).await {
                    Ok(details) => details,
                    Err(problem @ Problem::Limit(_)) => {
                        self.record_failure(problem)?;
                        return Ok(());
                    }
                    Err(problem) => {
                        self.record_failure(problem)?;
                        continue;
                    }
                };
                if details.version.project != *project {
                    self.report.record(Problem::AmbiguousIdentity);
                    continue;
                }
                for file in &details.files {
                    let to = Selection {
                        project: project.clone(),
                        version: version.id.clone(),
                        file: Some(file.id.clone()),
                    };
                    if original.is_some_and(|from| from == &to)
                        || matches!(&seed, Seed::Root(root) if root.file.is_none()
                            && self.baseline.graph.roots.iter().any(|&id| selection_for(&self.baseline.graph.nodes[id]) == to))
                    {
                        continue;
                    }
                    if !matches!(file.download, DownloadAccess::Direct { .. })
                        && manual_route(file).is_none()
                    {
                        if matches!(file.download, DownloadAccess::Unknown) {
                            self.report.record(Problem::DownloadAccessUnknown);
                        }
                        continue;
                    }
                    if self.stop()? {
                        return Ok(());
                    }
                    let change = match &seed {
                        Seed::Root(from) => AlternativeChange::ReplaceRoot {
                            from: from.clone(),
                            to,
                        },
                        _ => AlternativeChange::SelectDependency {
                            from: original.cloned(),
                            to,
                        },
                    };
                    self.verify(change, resolves).await?;
                }
            }
        }
        Ok(())
    }

    async fn verify(
        &mut self,
        change: AlternativeChange,
        resolves: &[Issue],
    ) -> Result<(), SourceError> {
        let mut choices = self.policy.choices.clone();
        let mut roots = self.request.roots.to_vec();
        let identities = matching_identities(self.request.memberships);
        let identity;
        let mut policy = self.policy;
        match &change {
            AlternativeChange::ReplaceRoot { from, to } => {
                for root in &mut roots {
                    if root == from {
                        *root = to.clone();
                    }
                }
            }
            AlternativeChange::SelectDependency { to, .. } => {
                identity = identities
                    .get(&to.project)
                    .copied()
                    .flatten()
                    .map(ProjectIdentity::Canonical)
                    .unwrap_or_else(|| ProjectIdentity::Source(to.project.clone()));
                policy.forced = Some((&identity, to));
            }
            AlternativeChange::OmitRelationship(choice) => {
                choices.remove(choice);
            }
        }
        policy.choices = &choices;
        let request = ResolveRequest {
            roots: &roots,
            ..self.request.clone()
        };
        self.report.checked += 1;
        let passes = (MAX_EXTRA_PASSES - (self.metadata.stats.passes - self.first_pass))
            .min(self.resolver.limits.passes)
            .min(2);
        let replay = self
            .resolver
            .solve(
                &request,
                Some(self.context),
                self.metadata,
                Some(policy),
                passes,
            )
            .await?;
        for issue in &replay.graph.issues {
            self.record_failure(issue.problem.clone())?;
        }
        let report = replay.compatibility.expect("preview assessment");
        let state = report.state;
        if !replay.graph.is_complete() || state != State::CompatibleMetadata {
            if replay.graph.is_complete() {
                match state {
                    State::Unknown => self.report.record(Problem::UnknownCompatibility),
                    State::PotentialConflict => {
                        if report.findings.is_empty() {
                            self.report.record(Problem::ConflictingEvidence);
                        } else {
                            for finding in report.findings {
                                self.report.record(finding.issue.problem);
                            }
                        }
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        let files: Vec<_> = replay
            .graph
            .nodes
            .iter()
            .map(selection_for)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let AlternativeChange::SelectDependency { to, .. } = &change
            && !files.contains(to)
        {
            return Ok(());
        }
        let mut manual_downloads = Vec::new();
        for selection in &files {
            let file = self
                .metadata
                .cached_file(selection.file.as_ref().expect("exact selection"))
                .ok_or(SourceError::InvalidResponse)?;
            match &file.download {
                DownloadAccess::Direct { .. } => {}
                _ => {
                    let Some((official_url, reason)) = manual_route(file) else {
                        return Ok(());
                    };
                    manual_downloads.push(ManualDownload {
                        file: file.id.clone(),
                        official_url,
                        reason,
                    });
                }
            }
        }
        if !self.results.iter().any(|result| result.change == change) {
            self.results.push(Alternative {
                change,
                resolves: resolves.to_vec(),
                files,
                manual_downloads,
            });
        }
        Ok(())
    }
}
