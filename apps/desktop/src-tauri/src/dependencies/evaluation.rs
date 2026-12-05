//! Classify evidence by authority and scope. Repeated reports never add weight.

use std::collections::BTreeMap;

use serde::Serialize;

use super::*;
use crate::{providers::ContentKind, text::fold};

const MAX_SNAPSHOTS: usize = 32;
const MAX_INDEXED_RELATIONS: usize = 256;
const MAX_REVERSE_RESULTS: usize = 32;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct EvidenceReference {
    pub origin: RelationOrigin,
    pub source: EvidenceSource,
    pub observed_at_unix_ms: Option<u64>,
    pub api_version: Option<String>,
    pub rule: String,
    pub locator: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AssessedRelationship {
    pub origin: RelationOrigin,
    pub target: RelationTarget,
    pub label: Option<String>,
    pub kind: RelationKind,
    pub context: RelationContext,
    pub existence: EvidenceStatus,
    pub kind_status: EvidenceStatus,
    pub reason: &'static str,
    pub identity_reason: Option<String>,
    pub evidence: Vec<EvidenceReference>,
}

fn declaration(evidence: &DependencyObservation) -> bool {
    matches!(
        evidence.evidence_source,
        EvidenceSource::OfficialApi
            | EvidenceSource::FileMetadata
            | EvidenceSource::LocalDescriptor
            | EvidenceSource::UserConfirmation
    ) && matches!(
        evidence.evidence_status,
        EvidenceStatus::Declared | EvidenceStatus::Confirmed
    )
}

fn metadata(observation: &DependencyObservation, key: &str) -> Option<String> {
    let value = observation.provenance.source_metadata.get(key)?.as_str()?;
    Some(
        value
            .chars()
            .filter(|ch| !ch.is_control())
            .take(160)
            .collect(),
    )
}

fn base_assessment(
    observation: &DependencyObservation,
) -> (EvidenceStatus, EvidenceStatus, &'static str) {
    use EvidenceStatus::*;
    if observation.evidence_status == Contradictory {
        return (Contradictory, Contradictory, "contradictory_observation");
    }
    if observation.evidence_source == EvidenceSource::LocalDescriptor
        && observation.evidence_status == Inferred
    {
        return (Inferred, Declared, "mod_id_candidate");
    }
    if declaration(observation) {
        let typed_target =
            observation.target.project.is_some() || observation.target.artifact.is_some();
        let existence = if typed_target { Confirmed } else { Declared };
        let kind = if matches!(observation.kind, RelationKind::Unknown(_)) {
            Unknown
        } else {
            existence
        };
        return (
            existence,
            kind,
            if !typed_target {
                "unresolved_declaration"
            } else if kind == Unknown {
                "unknown_relation_type"
            } else {
                "structured_declaration"
            },
        );
    }
    match observation.kind {
        RelationKind::Mention => (Unknown, Unknown, "mention"),
        RelationKind::NotRequired => (Unknown, Inferred, "negated_requirement"),
        RelationKind::Ambiguous | RelationKind::Unknown(_) => {
            (Unknown, Unknown, "ambiguous_wording")
        }
        _ if observation.evidence_status == Unknown => (Unknown, Unknown, "insufficient_evidence"),
        _ => (Inferred, Inferred, "inferred_relationship"),
    }
}

fn scope_overlaps(left: &DependencyObservation, right: &DependencyObservation) -> bool {
    if left.origin.project != right.origin.project {
        return false;
    }
    match (&left.origin.artifact, &right.origin.artifact) {
        (Some(Artifact::Version(version)), Some(Artifact::File(file)))
        | (Some(Artifact::File(file)), Some(Artifact::Version(version))) => {
            version == &file.version
        }
        (a, b) => a == b,
    }
}

fn context_overlaps<T: PartialEq>(left: &Option<Vec<T>>, right: &Option<Vec<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.iter().any(|entry| right.contains(entry)),
        _ => true,
    }
}

fn same_target(left: &RelationTarget, right: &RelationTarget) -> bool {
    match (
        &left.project,
        &right.project,
        &left.artifact,
        &right.artifact,
    ) {
        (_, _, Some(a), Some(b)) => {
            a == b
                && !matches!((&left.project, &right.project),
            (Some(a), Some(b)) if a != b)
        }
        (Some(a), Some(b), _, _) => a == b,
        _ => false,
    }
}

fn kinds_conflict(left: &RelationKind, right: &RelationKind) -> bool {
    use RelationKind::*;
    matches!(
        (left, right),
        (
            Incompatible,
            Required | Optional | Recommended | Embedded | Addon | Dependent
        ) | (
            Required | Optional | Recommended | Embedded | Addon | Dependent,
            Incompatible
        ) | (Required, Optional | NotRequired)
            | (Optional | NotRequired, Required)
    )
}

fn evidence_reference(observation: &DependencyObservation) -> EvidenceReference {
    EvidenceReference {
        origin: observation.origin.clone(),
        source: observation.evidence_source,
        observed_at_unix_ms: observation.provenance.fetched_at_unix_ms,
        api_version: observation.provenance.api_version.clone(),
        rule: metadata(observation, "rule").unwrap_or_else(|| {
            if observation.evidence_status == EvidenceStatus::Inferred {
                "mod_id_candidate"
            } else {
                "declaration"
            }
            .into()
        }),
        locator: observation
            .provenance
            .official_url
            .as_deref()
            .and_then(super::discovery::official_link)
            .or_else(|| metadata(observation, "descriptor")),
    }
}

/// Keep each asserted type and its exact scope available for explanation. A
/// conflict between structured reports invalidates the type while both reports
/// still establish that the target is related. Raw ranges are never compared.
pub fn evaluate(observations: &[DependencyObservation]) -> Vec<AssessedRelationship> {
    assess(observations, false)
}

pub(super) fn evaluate_for_resolution(
    observations: &[DependencyObservation],
) -> Vec<AssessedRelationship> {
    assess(observations, true)
}

fn assess(
    observations: &[DependencyObservation],
    defer_incompatibility: bool,
) -> Vec<AssessedRelationship> {
    let mut assessed: Vec<AssessedRelationship> = Vec::new();
    for observation in observations {
        let label = metadata(observation, "label");
        let identity_reason = metadata(observation, "identity");
        let (existence, mut kind_status, mut reason) = base_assessment(observation);
        let mut evidence = vec![evidence_reference(observation)];
        for other in observations.iter().filter(|other| {
            !std::ptr::eq(*other, observation)
                && scope_overlaps(observation, other)
                && context_overlaps(
                    &observation.context.game_versions,
                    &other.context.game_versions,
                )
                && context_overlaps(&observation.context.loaders, &other.context.loaders)
                && context_overlaps(&observation.context.sides, &other.context.sides)
                && same_target(&observation.target, &other.target)
                && kinds_conflict(&observation.kind, &other.kind)
                && !(defer_incompatibility && matches!(
                    (observation.context.version_constraint.as_deref().and_then(literal_version_constraint),
                     other.context.version_constraint.as_deref().and_then(literal_version_constraint)),
                    (Some(left), Some(right)) if left != right
                ))
                && !(defer_incompatibility
                    && (observation.kind == RelationKind::Incompatible
                        || other.kind == RelationKind::Incompatible))
        }) {
            if declaration(observation) && declaration(other) {
                kind_status = EvidenceStatus::Contradictory;
                reason = "conflicting_declarations";
                evidence.push(evidence_reference(other));
            } else if !declaration(observation)
                && !declaration(other)
                && observation.origin.artifact.is_none()
                && other.origin.artifact.is_none()
            {
                kind_status = EvidenceStatus::Contradictory;
                reason = "conflicting_description";
                evidence.push(evidence_reference(other));
            }
        }
        if let Some(existing) = assessed.iter_mut().find(|entry| {
            entry.origin == observation.origin
                && entry.target == observation.target
                && entry.kind == observation.kind
                && entry.context == observation.context
                && entry.existence == existence
                && entry.kind_status == kind_status
                && entry.identity_reason == identity_reason
                && entry.label.as_deref().map(fold) == label.as_deref().map(fold)
        }) {
            existing.evidence.extend(evidence);
            if label < existing.label {
                existing.label = label;
            }
        } else {
            assessed.push(AssessedRelationship {
                origin: observation.origin.clone(),
                target: observation.target.clone(),
                label,
                kind: observation.kind.clone(),
                context: observation.context.clone(),
                existence,
                kind_status,
                reason,
                identity_reason,
                evidence,
            });
        }
    }
    for row in &mut assessed {
        row.evidence.sort_unstable_by(|a, b| {
            (
                &a.origin,
                a.source,
                &a.rule,
                &a.locator,
                &a.api_version,
                b.observed_at_unix_ms,
            )
                .cmp(&(
                    &b.origin,
                    b.source,
                    &b.rule,
                    &b.locator,
                    &b.api_version,
                    a.observed_at_unix_ms,
                ))
        });
        row.evidence.dedup_by(|a, b| {
            a.origin == b.origin
                && a.source == b.source
                && a.rule == b.rule
                && a.locator == b.locator
                && a.api_version == b.api_version
        });
    }
    assessed.sort_by(|a, b| {
        (
            &a.origin,
            &a.target,
            &a.kind,
            &a.label,
            a.reason,
            &a.context,
            &a.identity_reason,
            a.existence,
            a.kind_status,
        )
            .cmp(&(
                &b.origin,
                &b.target,
                &b.kind,
                &b.label,
                b.reason,
                &b.context,
                &b.identity_reason,
                b.existence,
                b.kind_status,
            ))
    });
    assessed
}

/// One active catalog search owns this index. It keeps safe projections only
/// and replaces a previous read of the same version or description.
#[derive(Default)]
pub struct ReverseIndex {
    snapshots: BTreeMap<RelationOrigin, Vec<AssessedRelationship>>,
}

#[derive(Debug, Default, Serialize)]
pub struct ReverseRelationships {
    pub coverage: ReverseCoverage,
    pub entries: Vec<ReverseRelationship>,
    pub official_url: Option<String>,
}

#[derive(Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReverseCoverage {
    Partial,
    #[default]
    Unavailable,
}

#[derive(Debug, Serialize)]
pub struct ReverseRelationship {
    pub origin_kind: Option<ContentKind>,
    pub observation: AssessedRelationship,
}

impl ReverseIndex {
    pub fn replace(&mut self, scope: RelationOrigin, rows: &[AssessedRelationship]) {
        self.snapshots.remove(&scope);
        if self.snapshots.len() >= MAX_SNAPSHOTS {
            return;
        }
        let slots =
            MAX_INDEXED_RELATIONS.saturating_sub(self.snapshots.values().map(Vec::len).sum());
        self.snapshots.insert(
            scope,
            rows.iter()
                .filter(|row| {
                    row.target.project.is_some()
                        && row.target.project.as_ref() != Some(&row.origin.project)
                        && row
                            .target
                            .filename
                            .as_ref()
                            .is_none_or(|value| value.len() <= 256)
                        && row
                            .target
                            .declared_mod_id
                            .as_ref()
                            .is_none_or(|value| value.len() <= 128)
                        && row
                            .context
                            .version_constraint
                            .as_ref()
                            .is_none_or(|value| value.len() <= 512)
                        && row.existence == EvidenceStatus::Confirmed
                        && row.kind_status == EvidenceStatus::Confirmed
                        && matches!(
                            row.kind,
                            RelationKind::Required
                                | RelationKind::Optional
                                | RelationKind::Addon
                                | RelationKind::Recommended
                                | RelationKind::Dependent
                        )
                })
                .take(slots)
                .cloned()
                .collect(),
        );
    }

    pub fn read(
        &self,
        project: &ProjectId,
        catalog: &super::discovery::DiscoveryCatalog,
        official_url: Option<String>,
    ) -> ReverseRelationships {
        let entries = self
            .snapshots
            .values()
            .flatten()
            .filter(|row| row.target.project.as_ref() == Some(project))
            .take(MAX_REVERSE_RESULTS)
            .map(|row| ReverseRelationship {
                origin_kind: catalog.kind(&row.origin.project),
                observation: row.clone(),
            })
            .collect();
        ReverseRelationships {
            coverage: if self.snapshots.is_empty() {
                ReverseCoverage::Unavailable
            } else {
                ReverseCoverage::Partial
            },
            entries,
            official_url,
        }
    }
}
