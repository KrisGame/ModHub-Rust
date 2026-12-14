//! Metadata-only compatibility. Each input record is bound to an exact scope.

pub mod artifact;
pub mod versions;

use std::collections::BTreeMap;

use super::graph::{DependencyGraph, EdgeId, Issue, NodeId, Problem, Selection};
use crate::providers::{ContentKind, FileId, GameVersion, Loader, ProjectId, VersionId};
use versions::{Syntax, Verdict};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Subject {
    Project(ProjectId),
    Version(VersionId),
    File(FileId),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Client,
    Server,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Environment {
    pub game_version: GameVersion,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub java_version: Option<String>,
    pub side: Option<Side>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Constraint {
    pub syntax: Syntax,
    pub expression: String,
}

/// A present but empty runtime constraint list declares no restriction.
/// Missing fields represent missing evidence. Independent records are retained
/// to distinguish disagreement from a single known mismatch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Metadata {
    pub artifact: Option<artifact::Evidence>,
    pub kind: Option<ContentKind>,
    pub game_versions: Option<Vec<GameVersion>>,
    pub game_constraints: Option<Vec<Constraint>>,
    pub loaders: Option<Vec<Loader>>,
    pub loader_versions: Option<Vec<Constraint>>,
    pub java_versions: Option<Vec<Constraint>>,
    pub sides: Option<Vec<Side>>,
    pub mod_ids: Option<Vec<String>>,
}

#[derive(Default)]
pub struct Inputs<'a> {
    pub loader_version: Option<String>,
    pub java_version: Option<String>,
    pub side: Option<Side>,
    /// Files that remain in the resulting set, after any caller-approved replacements.
    pub installed: &'a [Selection],
    pub metadata: BTreeMap<Subject, Vec<Metadata>>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum State {
    CompatibleMetadata,
    Unknown,
    PotentialConflict,
    Incompatible,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Field {
    ContentKind,
    GameVersion,
    Loader,
    LoaderVersion,
    Java,
    Side,
    ModIds,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Code {
    MissingMetadata,
    MissingEnvironment,
    Unsupported,
    ConflictingMetadata,
    Mismatch,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Reason {
    pub field: Field,
    pub code: Code,
    pub expected: Vec<String>,
    pub actual: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assessment {
    pub subject: Subject,
    pub state: State,
    pub reasons: Vec<Reason>,
}

impl Assessment {
    fn add(&mut self, field: Field, code: Code, expected: Vec<String>, actual: Option<String>) {
        self.state = self.state.max(match code {
            Code::Mismatch => State::Incompatible,
            Code::ConflictingMetadata => State::PotentialConflict,
            _ => State::Unknown,
        });
        self.reasons.push(Reason {
            field,
            code,
            expected,
            actual,
        });
    }

    fn check(&mut self, field: Field, actual: Option<String>, facts: Vec<(Vec<String>, Verdict)>) {
        let expected = facts
            .iter()
            .flat_map(|(values, _)| values.iter().cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let has = |result| facts.iter().any(|(_, verdict)| *verdict == result);
        let code = if facts.is_empty() {
            Code::MissingMetadata
        } else if has(Verdict::Match) && has(Verdict::Mismatch) {
            Code::ConflictingMetadata
        } else if has(Verdict::Mismatch) {
            Code::Mismatch
        } else if has(Verdict::Unsupported) {
            Code::Unsupported
        } else if has(Verdict::MissingVersion) {
            Code::MissingEnvironment
        } else {
            return;
        };
        self.add(field, code, expected, actual);
    }
}

fn listed<T: Eq>(
    records: &[Metadata],
    get: impl Fn(&Metadata) -> Option<&Vec<T>>,
    actual: Option<&T>,
    display: impl Fn(&T) -> String,
) -> Vec<(Vec<String>, Verdict)> {
    records
        .iter()
        .filter_map(get)
        .filter(|values| !values.is_empty())
        .map(|values| {
            let verdict = match actual {
                Some(value) if values.contains(value) => Verdict::Match,
                Some(_) => Verdict::Mismatch,
                None => Verdict::MissingVersion,
            };
            (values.iter().map(&display).collect(), verdict)
        })
        .collect()
}

fn runtime(
    records: &[Metadata],
    get: impl Fn(&Metadata) -> Option<&Vec<Constraint>>,
    actual: Option<&str>,
) -> Vec<(Vec<String>, Verdict)> {
    records
        .iter()
        .filter_map(get)
        .map(|constraints| {
            let mut verdict = Verdict::Match;
            for constraint in constraints {
                let next = versions::evaluate(constraint.syntax, &constraint.expression, actual);
                verdict = match (verdict, next) {
                    (Verdict::Mismatch, _) | (_, Verdict::Mismatch) => Verdict::Mismatch,
                    (Verdict::Unsupported, _) | (_, Verdict::Unsupported) => Verdict::Unsupported,
                    (Verdict::MissingVersion, _) | (_, Verdict::MissingVersion) => {
                        Verdict::MissingVersion
                    }
                    _ => Verdict::Match,
                };
            }
            (
                constraints
                    .iter()
                    .map(|constraint| constraint.expression.clone())
                    .collect(),
                verdict,
            )
        })
        .collect()
}

pub fn assess(subject: Subject, environment: &Environment, records: &[Metadata]) -> Assessment {
    let mut report = Assessment {
        subject,
        state: State::CompatibleMetadata,
        reasons: Vec::new(),
    };
    let kinds: std::collections::BTreeSet<_> = records
        .iter()
        .filter_map(|record| record.kind.as_ref())
        .collect();
    let kind = if kinds.len() == 1 {
        kinds.first().copied()
    } else {
        None
    };
    match (kind, kinds.is_empty(), environment.side) {
        (None, true, _) => report.add(Field::ContentKind, Code::MissingMetadata, vec![], None),
        (None, false, _) => report.add(
            Field::ContentKind,
            Code::ConflictingMetadata,
            kinds.iter().map(|kind| format!("{kind:?}")).collect(),
            None,
        ),
        (Some(ContentKind::Other(kind)), _, _) => report.add(
            Field::ContentKind,
            Code::Unsupported,
            vec![],
            Some(kind.clone()),
        ),
        (Some(ContentKind::ResourcePack | ContentKind::ShaderPack), _, Some(Side::Server)) => {
            report.add(
                Field::Side,
                Code::Mismatch,
                vec!["Client".into()],
                Some("Server".into()),
            )
        }
        (Some(ContentKind::ResourcePack | ContentKind::ShaderPack), _, None) => report.add(
            Field::Side,
            Code::MissingEnvironment,
            vec!["Client".into()],
            None,
        ),
        _ => {}
    }
    let game = environment.game_version.0.as_str();
    let mut game_facts = listed(
        records,
        |r| r.game_versions.as_ref(),
        Some(&environment.game_version),
        |v| v.0.as_str().into(),
    );
    game_facts.extend(runtime(
        records,
        |r| r.game_constraints.as_ref(),
        Some(game),
    ));
    report.check(Field::GameVersion, Some(game.into()), game_facts);
    let uses_loader = matches!(
        kind,
        None | Some(ContentKind::Mod | ContentKind::Modpack | ContentKind::Other(_))
    );
    if uses_loader
        || records.iter().any(|r| {
            r.loaders
                .as_ref()
                .is_some_and(|loaders| !loaders.is_empty())
        })
    {
        report.check(
            Field::Loader,
            Some(format!("{:?}", environment.loader)),
            listed(
                records,
                |r| r.loaders.as_ref(),
                Some(&environment.loader),
                |loader| format!("{loader:?}"),
            ),
        );
    }
    if uses_loader || records.iter().any(|r| r.loader_versions.is_some()) {
        report.check(
            Field::LoaderVersion,
            environment.loader_version.clone(),
            runtime(
                records,
                |r| r.loader_versions.as_ref(),
                environment.loader_version.as_deref(),
            ),
        );
    }
    if uses_loader || records.iter().any(|r| r.java_versions.is_some()) {
        report.check(
            Field::Java,
            environment.java_version.clone(),
            runtime(
                records,
                |r| r.java_versions.as_ref(),
                environment.java_version.as_deref(),
            ),
        );
    }
    if uses_loader || records.iter().any(|r| r.sides.is_some()) {
        report.check(
            Field::Side,
            environment.side.map(|side| format!("{side:?}")),
            listed(
                records,
                |r| r.sides.as_ref(),
                environment.side.as_ref(),
                |side| format!("{side:?}"),
            ),
        );
    }
    if kind == Some(&ContentKind::Mod) && matches!(report.subject, Subject::File(_)) {
        let lists: std::collections::BTreeSet<_> = records
            .iter()
            .filter_map(|r| r.mod_ids.as_ref())
            .filter(|ids| !ids.is_empty())
            .map(|ids| {
                ids.iter()
                    .map(String::as_str)
                    .collect::<std::collections::BTreeSet<_>>()
            })
            .collect();
        if lists.is_empty() {
            report.add(Field::ModIds, Code::MissingMetadata, vec![], None);
        } else if lists.len() > 1 {
            report.add(
                Field::ModIds,
                Code::ConflictingMetadata,
                lists
                    .into_iter()
                    .map(|list| list.into_iter().collect::<Vec<_>>().join(", "))
                    .collect(),
                None,
            );
        }
    }
    report.reasons.sort();
    report.reasons.dedup();
    report
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finding {
    pub issue: Issue,
    /// One deterministic root path for each implicated requirement or node.
    pub paths: Vec<Vec<EdgeId>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphAssessment {
    pub state: State,
    pub nodes: BTreeMap<NodeId, Vec<Assessment>>,
    pub findings: Vec<Finding>,
}

impl GraphAssessment {
    pub(crate) fn include_version(&mut self, id: NodeId, report: Assessment) {
        for reason in &report.reasons {
            self.state = self.state.max(match reason.code {
                Code::Mismatch => State::Incompatible,
                Code::ConflictingMetadata => State::PotentialConflict,
                Code::MissingEnvironment | Code::Unsupported => State::Unknown,
                Code::MissingMetadata => continue,
            });
        }
        self.nodes.entry(id).or_default().insert(0, report);
    }
}

pub fn assess_graph(
    graph: &DependencyGraph,
    environment: &Environment,
    inputs: &Inputs<'_>,
) -> GraphAssessment {
    let mut state = if graph.nodes.is_empty() {
        State::Unknown
    } else {
        State::CompatibleMetadata
    };
    let mut nodes = BTreeMap::new();
    let provided = artifact::provided(graph, inputs);
    let mut ids = BTreeMap::<&str, Vec<(NodeId, bool)>>::new();
    for (id, node) in graph.nodes.iter().enumerate() {
        let subject = Subject::File(node.file.clone());
        let records = inputs
            .metadata
            .get(&subject)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut report = assess(subject, environment, records);
        for evidence in records.iter().filter_map(|record| record.artifact.as_ref()) {
            evidence.check(&provided, &mut report);
        }
        state = state.max(report.state);
        nodes.insert(id, vec![report]);
        let lists: Vec<_> = records
            .iter()
            .filter_map(|r| r.mod_ids.as_ref())
            .filter(|ids| !ids.is_empty())
            .collect();
        for mod_id in lists.iter().flat_map(|ids| ids.iter()) {
            let owners = ids.entry(mod_id).or_default();
            if owners.last().is_none_or(|(node, _)| *node != id) {
                owners.push((id, lists.iter().all(|ids| ids.contains(mod_id))));
            }
        }
    }
    let duplicates = ids
        .into_iter()
        .filter(|(_, nodes)| nodes.len() > 1)
        .map(|(mod_id, nodes)| Issue {
            root: None,
            node: None,
            edge: None,
            problem: Problem::DuplicateModId {
                mod_id: mod_id.into(),
                confirmed: nodes.iter().filter(|(_, certain)| *certain).count() >= 2,
                nodes: nodes.into_iter().map(|(node, _)| node).collect(),
            },
        });
    let findings = graph
        .issues
        .iter()
        .cloned()
        .chain(duplicates)
        .map(|issue| {
            let mut paths = Vec::new();
            let mut path_for_edge = |edge: EdgeId| {
                if let Some(mut path) = graph
                    .edges
                    .get(edge)
                    .and_then(|edge| graph.path_to(edge.from))
                {
                    path.push(edge);
                    paths.push(path);
                }
            };
            if let Some(edge) = issue.edge {
                path_for_edge(edge);
            }
            match &issue.problem {
                Problem::VersionConflict { edges, .. } => {
                    edges.iter().copied().for_each(path_for_edge)
                }
                Problem::DuplicateModId { nodes, .. } => {
                    paths.extend(nodes.iter().filter_map(|id| graph.path_to(*id)))
                }
                _ if issue.edge.is_none() => {
                    paths.extend(issue.node.and_then(|id| graph.path_to(id)))
                }
                _ => {}
            }
            state = state.max(match &issue.problem {
                Problem::ArtifactCompatibility(report) => report.state,
                Problem::VersionConstraint {
                    verdict: Verdict::Mismatch,
                    ..
                }
                | Problem::RuntimeConstraint {
                    verdict: Verdict::Mismatch,
                    ..
                }
                | Problem::VersionConflict { .. }
                | Problem::PinnedConflict { .. }
                | Problem::GameVersionMismatch
                | Problem::LoaderMismatch
                | Problem::Incompatible { .. }
                | Problem::DuplicateModId {
                    confirmed: true, ..
                } => State::Incompatible,
                Problem::DuplicateModId {
                    confirmed: false, ..
                }
                | Problem::OptionalConstraint { .. }
                | Problem::ConflictingEvidence
                | Problem::AmbiguousIdentity
                | Problem::AmbiguousFile => State::PotentialConflict,
                _ => State::Unknown,
            });
            Finding { issue, paths }
        })
        .collect();
    GraphAssessment {
        state,
        nodes,
        findings,
    }
}
