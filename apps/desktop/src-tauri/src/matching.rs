//! In-memory domain contracts. Assessments do not modify project membership.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::providers::{ContentKind, FileHash, FileId, ProjectId, VersionId};

pub mod candidates;
pub mod catalog;
pub mod evaluation;
pub mod storage;

/// Assigned independently of project labels and reused across revisions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "Uuid", into = "Uuid")]
pub struct CanonicalProjectId(Uuid);

impl TryFrom<Uuid> for CanonicalProjectId {
    type Error = &'static str;
    fn try_from(id: Uuid) -> Result<Self, Self::Error> {
        if id.get_version() != Some(uuid::Version::Random)
            || id.get_variant() != uuid::Variant::RFC4122
        {
            return Err("expected canonical UUID v4");
        }
        Ok(Self(id))
    }
}

impl From<CanonicalProjectId> for Uuid {
    fn from(id: CanonicalProjectId) -> Self {
        id.0
    }
}

/// A canonical identity can be revised without changing source identifiers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CanonicalIdentity {
    pub id: CanonicalProjectId,
    pub revision: std::num::NonZeroU64,
    pub projects: std::collections::BTreeSet<ProjectId>,
}

/// An unordered pair of distinct source-scoped projects. Equality is independent
/// of input order, including for two distinct projects from the same provider.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "(ProjectId, ProjectId)", into = "(ProjectId, ProjectId)")]
pub struct ProjectPair(ProjectId, ProjectId);

impl ProjectPair {
    fn projects(&self) -> (&ProjectId, &ProjectId) {
        (&self.0, &self.1)
    }

    fn contains(&self, id: &ProjectId) -> bool {
        &self.0 == id || &self.1 == id
    }
}

impl TryFrom<(ProjectId, ProjectId)> for ProjectPair {
    type Error = &'static str;
    fn try_from((left, right): (ProjectId, ProjectId)) -> Result<Self, Self::Error> {
        match left.cmp(&right) {
            std::cmp::Ordering::Less => Ok(Self(left, right)),
            std::cmp::Ordering::Greater => Ok(Self(right, left)),
            std::cmp::Ordering::Equal => Err("expected distinct projects"),
        }
    }
}

impl From<ProjectPair> for (ProjectId, ProjectId) {
    fn from(pair: ProjectPair) -> Self {
        (pair.0, pair.1)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "scope", content = "id", rename_all = "snake_case")]
pub enum Artifact {
    Version(VersionId),
    File(FileId),
}

/// References the observation without copying raw upstream documents or URLs.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceOrigin {
    pub project: ProjectId,
    pub artifact: Option<Artifact>,
    pub observed_at_unix_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvidenceStrength {
    Strong,
    Weak,
    Negative,
    Conflict,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceKind {
    OfficialCrossLink {
        verified: bool,
    },
    Repository {
        project_specific: bool,
    },
    FileHash {
        digest: FileHash,
    },
    /// An authoritative mapping of these exact projects, including a verified move.
    VerifiedProjectIdentity,
    OfficialSite,
    VerifiedAuthorId,
    AuthorName,
    NormalizedTitle,
    AlternativeTitle,
    Slug,
    Description,
    LocalModId,
    VersionPattern,
    PublicationDate,
    CompatibleKind,
    IncompatibleKind {
        left: ContentKind,
        right: ContentKind,
    },
    DifferentOwners,
    Fork,
    AddOn,
    IndependentProject,
    ContradictoryObservations,
    ConflictingProjectIdentities,
    ConflictingCrossLinks,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MatchingEvidence {
    pub kind: EvidenceKind,
    pub left: EvidenceOrigin,
    pub right: EvidenceOrigin,
}

impl MatchingEvidence {
    pub fn applies_to(&self, pair: &ProjectPair) -> bool {
        let valid_origin = |origin: &EvidenceOrigin| {
            let source = origin.project.0.source();
            match &origin.artifact {
                Some(Artifact::File(file)) => file.version.0.source() == source,
                Some(Artifact::Version(version)) => version.0.source() == source,
                None => true,
            }
        };
        valid_origin(&self.left)
            && valid_origin(&self.right)
            && ((self.left.project == pair.0 && self.right.project == pair.1)
                || (self.left.project == pair.1 && self.right.project == pair.0))
            && (!matches!(self.kind, EvidenceKind::FileHash { .. })
                || matches!(
                    (&self.left.artifact, &self.right.artifact),
                    (Some(Artifact::File(_)), Some(Artifact::File(_)))
                ))
    }

    pub fn strength(&self) -> EvidenceStrength {
        match self.kind {
            EvidenceKind::VerifiedProjectIdentity
            | EvidenceKind::OfficialCrossLink { verified: true }
            | EvidenceKind::Repository {
                project_specific: true,
            } if self.left.artifact.is_none() && self.right.artifact.is_none() => {
                EvidenceStrength::Strong
            }
            EvidenceKind::IncompatibleKind { .. }
            | EvidenceKind::ContradictoryObservations
            | EvidenceKind::ConflictingCrossLinks
            | EvidenceKind::ConflictingProjectIdentities => EvidenceStrength::Conflict,
            EvidenceKind::DifferentOwners
            | EvidenceKind::Fork
            | EvidenceKind::AddOn
            | EvidenceKind::IndependentProject => EvidenceStrength::Negative,
            _ => EvidenceStrength::Weak,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    InsufficientEvidence,
    Ambiguous,
    HighConfidence,
    Confirmed,
    Rejected,
    ManualConfirmed,
    ManualRejected,
}

/// One assessment of one pair. No inference is made through other pairs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairAssessment {
    pub pair: ProjectPair,
    pub algorithm_version: std::num::NonZeroU32,
    pub revision: std::num::NonZeroU64,
    pub status: Assessment,
    pub evidence: Vec<MatchingEvidence>,
}

impl PairAssessment {
    /// A reported status is descriptive. Review conflicting or mis-scoped
    /// observations before using it in a later membership operation.
    pub fn needs_review(&self) -> bool {
        self.evidence.iter().any(|evidence| {
            !evidence.applies_to(&self.pair)
                || matches!(
                    evidence.strength(),
                    EvidenceStrength::Negative | EvidenceStrength::Conflict
                )
        })
    }
}

#[cfg(test)]
mod tests;
