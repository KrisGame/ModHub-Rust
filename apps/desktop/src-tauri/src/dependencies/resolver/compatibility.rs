use super::*;
use crate::dependencies::compatibility::{Assessment, Field, Inputs, Metadata, assess, versions};

pub(super) fn version_assessment(
    version: &Version,
    inputs: &Inputs<'_>,
    environment: &Environment,
) -> Assessment {
    let subject = Subject::Version(version.id.clone());
    let mut records = inputs.metadata.get(&subject).cloned().unwrap_or_default();
    // A distribution marker on a verified pack is not a mod loader.
    let marker = match records.first().and_then(|m| m.kind.as_ref()) {
        Some(crate::providers::ContentKind::ResourcePack) => Some("minecraft"),
        Some(crate::providers::ContentKind::DataPack) => Some("datapack"),
        _ => None,
    };
    let loaders = version.loaders.clone().filter(|items| {
        !marker.is_some_and(|expected| {
            items
                .iter()
                .all(|l| matches!(l,Loader::Other(value) if value==expected))
        })
    });
    records.push(Metadata {
        game_versions: if version.project.0.source() == Source::Local {
            None
        } else {
            version.game_versions.clone()
        },
        loaders,
        ..Default::default()
    });
    assess(subject, environment, &records)
}

pub(super) fn bounded_inputs(inputs: &Inputs<'_>) -> bool {
    inputs.metadata.len() <= 4_096
        && inputs
            .loader_version
            .iter()
            .chain(&inputs.java_version)
            .all(|v| v.len() <= 1024)
        && inputs.metadata.values().all(|records| {
            records.len() <= 8
                && records.iter().all(|r| {
                    r.game_versions.as_ref().is_none_or(|v| v.len() <= 128)
                        && r.loaders.as_ref().is_none_or(|v| v.len() <= 16)
                        && r.sides.as_ref().is_none_or(|v| v.len() <= 2)
                        && r.mod_ids.as_ref().is_none_or(|v| {
                            v.len() <= 32 && v.iter().all(|id| !id.is_empty() && id.len() <= 128)
                        })
                        && [&r.game_constraints, &r.loader_versions, &r.java_versions]
                            .into_iter()
                            .flatten()
                            .all(|v| v.len() <= 16 && v.iter().all(|c| c.expression.len() <= 1024))
                })
        })
}

impl Pass<'_, '_, '_> {
    pub(super) fn check_runtime_dependency(
        &mut self,
        from: NodeId,
        edge: EdgeId,
        row: &AssessedRelationship,
        side_unknown: bool,
    ) -> bool {
        let Some((_, environment)) = self.context else {
            return false;
        };
        if row.origin.project.0.source() != Source::Local
            || !matches!(
                row.kind,
                RelationKind::Required | RelationKind::Incompatible
            )
            || !matches!(
                row.kind_status,
                EvidenceStatus::Confirmed | EvidenceStatus::Declared
            )
            || !row
                .evidence
                .iter()
                .any(|evidence| evidence.source == EvidenceSource::LocalDescriptor)
        {
            return false;
        }
        let (field, actual) = match row.target.declared_mod_id.as_deref() {
            Some("minecraft") => (
                Field::GameVersion,
                Some(environment.game_version.0.as_str()),
            ),
            Some("java") => (Field::Java, environment.java_version.as_deref()),
            Some("fabricloader") if environment.loader == Loader::Fabric => {
                (Field::LoaderVersion, environment.loader_version.as_deref())
            }
            Some("quilt_loader") if environment.loader == Loader::Quilt => {
                (Field::LoaderVersion, environment.loader_version.as_deref())
            }
            Some("forge") if environment.loader == Loader::Forge => {
                (Field::LoaderVersion, environment.loader_version.as_deref())
            }
            Some("neoforge") if environment.loader == Loader::NeoForge => {
                (Field::LoaderVersion, environment.loader_version.as_deref())
            }
            _ => return false,
        };
        let constraint = self
            .constraint(&row.context)
            .expect("compatibility context");
        let verdict = self.constraint_verdict(constraint, actual);
        let verdict = match (row.kind == RelationKind::Incompatible, verdict) {
            (true, Verdict::Match) => Verdict::Mismatch,
            (true, Verdict::Mismatch) => Verdict::Match,
            _ => verdict,
        };
        if side_unknown || verdict != Verdict::Match {
            self.graph.issues.push(Issue {
                node: Some(from),
                edge: Some(edge),
                ..issue(if side_unknown {
                    Problem::UnknownDependencySide
                } else {
                    Problem::RuntimeConstraint {
                        subject: Subject::File(self.graph.nodes[from].file.clone()),
                        field,
                        expected: constraint.map_or("*", |value| value.raw).into(),
                        actual: actual.map(str::to_owned),
                        verdict,
                    }
                })
            });
        }
        true
    }
    pub(super) async fn pinned_target(
        &mut self,
        target: &RelationTarget,
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<Option<Node>, Problem> {
        let project = match (&target.project, &target.artifact) {
            (Some(project), _) => project.clone(),
            (_, Some(Artifact::Version(version))) => {
                self.check_source_policy(version.0.source())?;
                self.metadata
                    .details(version)
                    .await?
                    .version
                    .project
                    .clone()
            }
            (_, Some(Artifact::File(file))) => {
                self.check_source_policy(file.version.0.source())?;
                self.metadata
                    .details(&file.version)
                    .await?
                    .version
                    .project
                    .clone()
            }
            _ => return Ok(None),
        };
        let identity = self.identity(&project)?;
        let mut failure = None;
        // Roots are built first. Reuse an already chosen file for the version
        // pin if it satisfies a more specific required file/filename.
        for root in self
            .request
            .roots
            .iter()
            .filter(|root| self.identity(&root.project).ok().as_ref() == Some(&identity))
            .cloned()
            .collect::<BTreeSet<_>>()
        {
            let file = match &target.artifact {
                Some(Artifact::File(file))
                    if root.file.is_none() && file.version == root.version =>
                {
                    Some(file.clone())
                }
                _ => root.file.clone(),
            };
            let candidate = Selection {
                file,
                ..root.clone()
            };
            let filename = if candidate.file.is_none() {
                target.filename.as_deref()
            } else {
                None
            };
            let result = self
                .resolve_selection(&candidate, filename, constraint)
                .await;
            match result {
                Ok(node) if self.matches(&node, target, constraint)? => return Ok(Some(node)),
                Ok(_) => {
                    failure.get_or_insert(Problem::PinnedConflict { selection: root });
                }
                Err(problem) => {
                    failure.get_or_insert(problem);
                }
            }
        }
        failure.map_or(Ok(None), Err)
    }

    pub(super) fn constraint<'c>(
        &self,
        context: &'c RelationContext,
    ) -> Result<Option<VersionRequirement<'c>>, Problem> {
        if self.context.is_none() {
            return exact_constraint(context).map(|raw| {
                raw.map(|raw| VersionRequirement {
                    raw,
                    syntax: Syntax::Literal,
                })
            });
        }
        let Some(raw) = context.version_constraint.as_deref() else {
            return Ok(None);
        };
        let syntax = context.constraint_syntax.unwrap_or_else(|| {
            if literal_version_constraint(raw).is_some() {
                Syntax::Literal
            } else {
                match self.request.loader {
                    Loader::Fabric => Syntax::Fabric,
                    Loader::Quilt => Syntax::Quilt,
                    Loader::Forge | Loader::NeoForge => Syntax::Maven,
                    Loader::Other(_) => Syntax::Literal,
                }
            }
        });
        Ok(Some(VersionRequirement { raw, syntax }))
    }

    pub(super) fn constraint_verdict(
        &self,
        requirement: Option<VersionRequirement<'_>>,
        actual: Option<&str>,
    ) -> Verdict {
        requirement.map_or(Verdict::Match, |requirement| {
            versions::evaluate(requirement.syntax, requirement.raw, actual)
        })
    }

    pub(super) fn check_constraint(
        &self,
        version: &Version,
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<(), Problem> {
        let verdict = self.constraint_verdict(constraint, version.version_number.as_deref());
        if verdict == Verdict::Match {
            Ok(())
        } else if self.context.is_none() {
            Err(Problem::MissingVersion)
        } else {
            Err(Problem::VersionConstraint {
                subject: Subject::Version(version.id.clone()),
                expected: constraint.expect("nonmatching constraint").raw.into(),
                actual: version.version_number.clone(),
                verdict,
            })
        }
    }

    pub(super) fn check_version_compatibility(&self, version: &Version) -> Result<(), Problem> {
        let (inputs, environment) = self.context.expect("compatibility context");
        reject(version_assessment(version, inputs, environment))
    }

    pub(super) fn file_assessment(&self, file: &FileId) -> Assessment {
        let (inputs, environment) = self.context.expect("compatibility context");
        let subject = Subject::File(file.clone());
        let records = inputs
            .metadata
            .get(&subject)
            .map(Vec::as_slice)
            .unwrap_or_default();
        assess(subject, environment, records)
    }

    pub(super) fn choose_compatible_file<'f>(
        &self,
        files: &'f [File],
        selected: Option<&FileId>,
        filename: Option<&str>,
    ) -> Result<&'f File, Problem> {
        let mut eligible = Vec::new();
        let mut rejected = None;
        let mut best = State::Incompatible;
        let mut unavailable = None;
        let mut manual = true;
        for file in files.iter().filter(|file| {
            selected.is_none_or(|id| file.id == *id)
                && filename.is_none_or(|name| file.filename == name)
        }) {
            let report = self.file_assessment(&file.id);
            if report.state == State::Incompatible {
                rejected.get_or_insert(Problem::ArtifactCompatibility(Box::new(report)));
                continue;
            }
            if !self.has_download_route(file)
                && file.id.version.0.source() != Source::Local
                && !self.installed_file_ids.contains(&file.id)
            {
                unavailable.get_or_insert_with(|| {
                    if self.policy.is_some() {
                        policy::access_problem(file)
                    } else {
                        Problem::FileUnavailable
                    }
                });
                continue;
            }
            let needs_manual =
                self.policy.is_some() && matches!(file.download, DownloadAccess::Manual { .. });
            if (report.state, needs_manual) < (best, manual) {
                best = report.state;
                manual = needs_manual;
                eligible.clear();
            }
            if (report.state, needs_manual) == (best, manual) {
                eligible.push(file);
            }
        }
        if eligible.is_empty() {
            return Err(unavailable.or(rejected).unwrap_or(Problem::MissingFile));
        }
        if eligible.len() == 1 {
            return Ok(eligible[0]);
        }
        let mut primary = eligible
            .into_iter()
            .filter(|file| file.primary == Some(true));
        match (primary.next(), primary.next()) {
            (Some(file), None) => Ok(file),
            _ => Err(Problem::AmbiguousFile),
        }
    }

    pub(super) fn bind_compatibility_edges(&mut self) {
        for id in 0..self.graph.edges.len() {
            if self.metadata.cancel.is_cancelled() {
                return;
            }
            if Instant::now() >= self.metadata.deadline {
                self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                return;
            }
            let edge = &self.graph.edges[id];
            if edge.selected_by_user
                || !matches!(edge.role, EdgeRole::Incompatible | EdgeRole::Advisory)
                || edge.relationship.kind_status != EvidenceStatus::Confirmed
            {
                continue;
            }
            let row = &edge.relationship;
            let requirement = self
                .constraint(&row.context)
                .expect("compatibility context");
            let mut binding = None;
            let mut problems = Vec::new();
            match self.target_nodes(&row.target) {
                Err(problem) => problems.push(problem),
                Ok(candidates) => {
                    for &target in candidates {
                        let node = &self.graph.nodes[target];
                        if self.matches(node, &row.target, None) != Ok(true)
                            || (requirement.is_some()
                                && row
                                    .target
                                    .project
                                    .as_ref()
                                    .is_some_and(|p| *p != node.project))
                        {
                            continue;
                        }
                        let verdict =
                            self.constraint_verdict(requirement, node.version_number.as_deref());
                        binding.get_or_insert(target);
                        match (edge.role, verdict) {
                            (EdgeRole::Incompatible, Verdict::Match) => {
                                problems.push(Problem::Incompatible { target })
                            }
                            (
                                EdgeRole::Incompatible,
                                Verdict::Unsupported | Verdict::MissingVersion,
                            ) => {
                                problems.push(Problem::VersionConstraint {
                                    subject: Subject::File(node.file.clone()),
                                    expected: requirement
                                        .map_or("", |requirement| requirement.raw)
                                        .into(),
                                    actual: node.version_number.clone(),
                                    verdict,
                                });
                            }
                            (EdgeRole::Advisory, verdict)
                                if verdict != Verdict::Match
                                    && row.kind == RelationKind::Optional =>
                            {
                                problems.push(Problem::OptionalConstraint {
                                    target,
                                    expected: requirement
                                        .map_or("", |requirement| requirement.raw)
                                        .into(),
                                    actual: node.version_number.clone(),
                                    verdict,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
            let from = edge.from;
            self.graph.edges[id].to = binding;
            self.graph
                .issues
                .extend(problems.into_iter().map(|problem| Issue {
                    node: Some(from),
                    edge: Some(id),
                    ..issue(problem)
                }));
        }
    }

    pub(super) async fn reconcile_compatibility(
        &mut self,
        tried: &mut BTreeMap<ProjectIdentity, BTreeSet<Selection>>,
    ) -> BTreeMap<ProjectIdentity, Selection> {
        let mut groups = BTreeMap::<ProjectIdentity, Vec<EdgeId>>::new();
        let mut pins = BTreeMap::<ProjectIdentity, Vec<&Selection>>::new();
        for root in self.request.roots {
            if let Ok(identity) = self.identity(&root.project) {
                pins.entry(identity).or_default().push(root);
            }
        }
        for (id, edge) in self.graph.edges.iter().enumerate() {
            if edge.role != EdgeRole::Required && !edge.selected_by_user {
                continue;
            }
            let identity = if let Some(project) = &edge.relationship.target.project {
                self.identity(project).ok()
            } else if let Some(node) = edge.to {
                Some(self.graph.nodes[node].identity.clone())
            } else {
                let version = match &edge.relationship.target.artifact {
                    Some(Artifact::Version(version)) => version,
                    Some(Artifact::File(file)) => &file.version,
                    None => continue,
                };
                if self.check_source_policy(version.0.source()).is_err() {
                    None
                } else {
                    self.metadata
                        .details(version)
                        .await
                        .ok()
                        .and_then(|details| self.identity(&details.version.project).ok())
                }
            };
            if let Some(identity) = identity {
                groups.entry(identity).or_default().push(id);
            }
        }
        for identity in pins.keys() {
            groups.entry(identity.clone()).or_default();
        }
        let mut next = self.preferences.clone();
        for (identity, edges) in &groups {
            if self.metadata.cancel.is_cancelled() || Instant::now() >= self.metadata.deadline {
                self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                return next;
            }
            let nodes = self.by_project.get(identity).cloned().unwrap_or_default();
            let pinned = pins.get(identity).map(Vec::as_slice).unwrap_or_default();
            let first = nodes.first().copied();
            let all_bound =
                first.is_some() && edges.iter().all(|&id| self.graph.edges[id].to == first);
            let fixed_count = pinned.iter().copied().collect::<BTreeSet<_>>().len();
            if nodes.len() <= 1 && (all_bound || edges.is_empty()) && fixed_count <= 1 {
                continue;
            }
            let matches = |this: &Self, node: &Node| {
                pinned.iter().all(|root| {
                    root.project == node.project
                        && root.version == node.version
                        && root.file.as_ref().is_none_or(|file| *file == node.file)
                }) && edges.iter().all(|&id| {
                    let row = &this.graph.edges[id].relationship;
                    this.matches(
                        node,
                        &row.target,
                        this.constraint(&row.context)
                            .expect("compatibility context"),
                    ) == Ok(true)
                })
            };
            let mut common = nodes
                .iter()
                .map(|&id| &self.graph.nodes[id])
                .find(|node| matches(self, node))
                .map(selection_for);
            let mut exhaustive = true;
            if common.is_none() && pinned.is_empty() && edges.len() >= 2 {
                // A witness can be older than every independently preferred version.
                let projects: BTreeSet<_> = edges
                    .iter()
                    .filter_map(|&id| self.graph.edges[id].relationship.target.project.clone())
                    .collect();
                for project in projects {
                    if self.check_source_policy(project.0.source()).is_err() {
                        continue;
                    }
                    let versions = match self.metadata.versions(&project).await {
                        Ok(versions) => versions,
                        Err(problem) => {
                            self.graph.issues.push(Issue {
                                edge: edges.first().copied(),
                                ..issue(problem)
                            });
                            exhaustive = false;
                            continue;
                        }
                    };
                    let mut candidates: Vec<_> = versions.iter().collect();
                    if let Some(policy) = self.policy {
                        candidates.sort_by_key(|version| {
                            policy
                                .settings
                                .channels
                                .rank(version.channel.as_ref())
                                .unwrap_or(u8::MAX)
                        });
                    }
                    for version in candidates {
                        if self.metadata.cancel.is_cancelled()
                            || Instant::now() >= self.metadata.deadline
                        {
                            self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                            return next;
                        }
                        if !edges.iter().all(|&id| {
                            let row = &self.graph.edges[id].relationship;
                            let requirement = self
                                .constraint(&row.context)
                                .expect("compatibility context");
                            let verdict = self
                                .constraint_verdict(requirement, version.version_number.as_deref());
                            if matches!(verdict, Verdict::Unsupported | Verdict::MissingVersion) {
                                exhaustive = false;
                            }
                            verdict == Verdict::Match
                                && match &row.target.artifact {
                                    Some(Artifact::Version(id)) => *id == version.id,
                                    Some(Artifact::File(id)) => id.version == version.id,
                                    None => true,
                                }
                        }) {
                            continue;
                        }
                        if self.check_policy(version).is_err()
                            || self.check_version_compatibility(version).is_err()
                        {
                            continue;
                        }
                        let selection = Selection {
                            project: project.clone(),
                            version: version.id.clone(),
                            file: None,
                        };
                        let details = match self.metadata.details(&selection.version).await {
                            Ok(details) => details,
                            Err(problem) => {
                                self.graph.issues.push(Issue {
                                    edge: edges.first().copied(),
                                    ..issue(problem)
                                });
                                exhaustive = false;
                                break;
                            }
                        };
                        let eligible: Vec<_> = details.files.iter().filter(|file| {
                            edges.iter().all(|&id| {
                                let target = &self.graph.edges[id].relationship.target;
                                !matches!(&target.artifact, Some(Artifact::File(exact)) if *exact != file.id)
                                    && target.filename.as_ref().is_none_or(|name| *name == file.filename)
                            })
                        }).cloned().collect();
                        match self.choose_compatible_file(&eligible, None, None) {
                            Ok(file) => {
                                let selection = Selection {
                                    file: Some(file.id.clone()),
                                    ..selection.clone()
                                };
                                if let Ok(node) =
                                    self.resolve_selection(&selection, None, None).await
                                    && matches(self, &node)
                                {
                                    common = Some(selection);
                                }
                            }
                            Err(Problem::AmbiguousFile) => {
                                exhaustive = false;
                                self.graph.issues.push(Issue {
                                    edge: edges.first().copied(),
                                    ..issue(Problem::AmbiguousFile)
                                });
                            }
                            Err(_) => {}
                        }
                        if common.is_some() {
                            break;
                        }
                    }
                    if common.is_some() {
                        break;
                    }
                }
            }
            if let Some(common) = common {
                next.insert(identity.clone(), common);
            } else if exhaustive
                && (nodes.len() > 1
                    || fixed_count > 1
                    || (nodes.len() == 1
                        && edges.len() >= 2
                        && edges.iter().all(|id| {
                            self.graph.edges[*id].to.is_some()
                                || self.graph.issues.iter().any(|issue| {
                                    issue.edge == Some(*id)
                                        && matches!(
                                            issue.problem,
                                            Problem::VersionConstraint {
                                                verdict: Verdict::Mismatch,
                                                ..
                                            }
                                        )
                                })
                        })))
            {
                self.graph.issues.push(issue(Problem::VersionConflict {
                    nodes,
                    edges: edges.clone(),
                }));
            }
        }
        if next == *self.preferences {
            self.retry_transitive(&groups, &pins, &mut next, tried)
                .await;
        }
        next
    }

    async fn retry_transitive(
        &mut self,
        groups: &BTreeMap<ProjectIdentity, Vec<EdgeId>>,
        pins: &BTreeMap<ProjectIdentity, Vec<&Selection>>,
        next: &mut BTreeMap<ProjectIdentity, Selection>,
        tried: &mut BTreeMap<ProjectIdentity, BTreeSet<Selection>>,
    ) {
        let mut origins = BTreeSet::new();
        for issue in &self.graph.issues {
            match &issue.problem {
                Problem::VersionConflict { edges, .. } => {
                    origins.extend(edges.iter().map(|&id| self.graph.edges[id].from));
                }
                Problem::Incompatible { target } => {
                    origins.insert(*target);
                    origins.extend(issue.node);
                }
                Problem::ArtifactCompatibility(_)
                | Problem::VersionConstraint {
                    verdict: Verdict::Mismatch,
                    ..
                }
                | Problem::RuntimeConstraint {
                    verdict: Verdict::Mismatch,
                    ..
                }
                | Problem::PinnedConflict { .. }
                | Problem::MissingVersion
                | Problem::MissingFile
                | Problem::FileUnavailable
                | Problem::AutomaticDownloadForbidden
                | Problem::DownloadAccessUnknown
                | Problem::ChannelExcluded(_)
                | Problem::SourceExcluded(_) => {
                    origins.extend(issue.node);
                }
                _ => {}
            }
        }
        let mut implicated = BTreeSet::new();
        for id in origins {
            implicated.insert(id);
            implicated.extend(
                self.graph
                    .path_to(id)
                    .into_iter()
                    .flatten()
                    .map(|edge| self.graph.edges[edge].from),
            );
        }
        for id in implicated.into_iter().rev() {
            let node = self.graph.nodes[id].clone();
            if pins.contains_key(&node.identity) {
                continue;
            }
            let Some(edges) = groups.get(&node.identity) else {
                continue;
            };
            if edges
                .iter()
                .any(|&id| self.graph.edges[id].relationship.target.artifact.is_some())
            {
                continue;
            }
            if self.check_source_policy(node.project.0.source()).is_err() {
                continue;
            }
            let attempts = tried.entry(node.identity.clone()).or_default();
            attempts.insert(selection_for(&node));
            let versions = match self.metadata.versions(&node.project).await {
                Ok(versions) => versions,
                Err(problem) => {
                    self.graph.issues.push(Issue {
                        node: Some(id),
                        ..issue(problem)
                    });
                    continue;
                }
            };
            let mut candidates: Vec<_> = versions.iter().collect();
            if let Some(policy) = self.policy {
                candidates.sort_by_key(|version| {
                    policy
                        .settings
                        .channels
                        .rank(version.channel.as_ref())
                        .unwrap_or(u8::MAX)
                });
            }
            for version in candidates {
                if self.metadata.cancel.is_cancelled() || Instant::now() >= self.metadata.deadline {
                    self.graph.issues.push(issue(Problem::Limit(Limit::Time)));
                    return;
                }
                if self.check_policy(version).is_err()
                    || self.check_version_compatibility(version).is_err()
                    || !edges.iter().all(|&id| {
                        let row = &self.graph.edges[id].relationship;
                        self.check_constraint(
                            version,
                            self.constraint(&row.context)
                                .expect("compatibility context"),
                        )
                        .is_ok()
                    })
                {
                    continue;
                }
                let filename = edges
                    .iter()
                    .find_map(|&id| self.graph.edges[id].relationship.target.filename.clone());
                let selection = Selection {
                    project: node.project.clone(),
                    version: version.id.clone(),
                    file: None,
                };
                let candidate = match self
                    .resolve_selection(&selection, filename.as_deref(), None)
                    .await
                {
                    Ok(candidate) => candidate,
                    Err(problem @ (Problem::Limit(_) | Problem::Provider(_))) => {
                        self.graph.issues.push(Issue {
                            node: Some(id),
                            ..issue(problem)
                        });
                        return;
                    }
                    Err(_) => continue,
                };
                if edges.iter().all(|&id| {
                    let row = &self.graph.edges[id].relationship;
                    self.matches(
                        &candidate,
                        &row.target,
                        self.constraint(&row.context)
                            .expect("compatibility context"),
                    ) == Ok(true)
                }) {
                    let candidate = selection_for(&candidate);
                    if attempts.insert(candidate.clone()) {
                        next.insert(node.identity, candidate);
                        return;
                    }
                }
            }
        }
    }
}

fn reject(report: Assessment) -> Result<(), Problem> {
    if report.state == State::Incompatible {
        Err(Problem::ArtifactCompatibility(Box::new(report)))
    } else {
        Ok(())
    }
}
