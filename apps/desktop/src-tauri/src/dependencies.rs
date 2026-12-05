//! Dependency observations in memory. A declaration records what a source
//! reports, even when its target is unresolved or the declaration conflicts.

pub mod compatibility;
pub mod discovery;
pub mod evaluation;
pub mod graph;
pub mod resolver;

use crate::{
    matching::{Artifact, CanonicalProjectId, catalog::Membership},
    providers::{
        Dependency, DependencyKind, GameVersion, Loader, ProjectId, Provenance, Source,
        SourceError, VersionId,
    },
};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub struct RelationOrigin {
    pub project: ProjectId,
    /// None denotes project scope. An artifact denotes version or file scope.
    pub artifact: Option<Artifact>,
}

#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub struct RelationTarget {
    pub project: Option<ProjectId>,
    pub artifact: Option<Artifact>,
    /// Source hints may accompany a typed ID or be the only known information.
    pub filename: Option<String>,
    pub declared_mod_id: Option<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ProjectIdentity {
    Source(ProjectId),
    Canonical(CanonicalProjectId),
}

impl RelationTarget {
    /// Apply current matching membership to the project only. The original
    /// project, version, file and evidence remain source-scoped.
    pub fn project_identity(&self, membership: Option<&Membership>) -> Option<ProjectIdentity> {
        let project = self.project.as_ref()?;
        Some(
            match membership.and_then(|group| group.canonical_for(project)) {
                Some(id) => ProjectIdentity::Canonical(id),
                None => ProjectIdentity::Source(project.clone()),
            },
        )
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Required,
    Optional,
    Recommended,
    Incompatible,
    Embedded,
    Addon,
    Dependent,
    Mention,
    Ambiguous,
    NotRequired,
    Unknown(String),
}

impl From<&DependencyKind> for RelationKind {
    fn from(kind: &DependencyKind) -> Self {
        match kind {
            DependencyKind::Required => Self::Required,
            DependencyKind::Optional => Self::Optional,
            DependencyKind::Incompatible => Self::Incompatible,
            DependencyKind::Embedded => Self::Embedded,
            DependencyKind::Other(raw) => Self::Unknown(raw.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    OfficialApi,
    FileMetadata,
    LocalDescriptor,
    OfficialLink,
    ProjectDescription,
    Indirect,
    UserConfirmation,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    Declared,
    Confirmed,
    Inferred,
    Unknown,
    Contradictory,
}

#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub struct RelationContext {
    pub game_versions: Option<Vec<GameVersion>>,
    pub loaders: Option<Vec<Loader>>,
    /// Source expression. Its syntax is specific to the source or loader.
    pub version_constraint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint_syntax: Option<compatibility::versions::Syntax>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sides: Option<Vec<compatibility::Side>>,
}

/// A literal equality is the only expression shared across provider dialects
/// by the basic resolver. All other syntax remains available as raw evidence.
fn literal_version_constraint(raw: &str) -> Option<&str> {
    raw.trim().strip_prefix('=').map(str::trim).filter(|value| {
        !value.is_empty()
            && value
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"._+-".contains(&ch))
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct DependencyObservation {
    pub origin: RelationOrigin,
    pub target: RelationTarget,
    pub kind: RelationKind,
    pub context: RelationContext,
    pub evidence_source: EvidenceSource,
    pub evidence_status: EvidenceStatus,
    /// Holds the observation time (when supplied) and source metadata for the
    /// duration of the operation, under the provider's storage policy.
    pub provenance: Provenance,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Forward,
    Reverse,
}

/// A reverse view references the original observation and preserves its kind,
/// origin and evidence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RelationView<'a> {
    pub observation: &'a DependencyObservation,
    pub direction: Direction,
}

impl DependencyObservation {
    /// Normalize one declaration from a version previously scoped to a
    /// project by the caller. Target project membership is still unverified.
    pub fn from_provider(
        project: &ProjectId,
        version: &VersionId,
        declaration: Dependency,
    ) -> Result<Self, SourceError> {
        let source = project.0.source();
        if source != version.0.source()
            || declaration.origin != *version
            || declaration
                .origin_file
                .as_ref()
                .is_some_and(|file| file.version != *version)
            || declaration
                .target_project
                .as_ref()
                .is_some_and(|id| id.0.source() != source)
            || declaration
                .target_version
                .as_ref()
                .is_some_and(|id| id.0.source() != source)
        {
            return Err(SourceError::InvalidResponse);
        }

        let evidence_source = match source {
            Source::Modrinth => EvidenceSource::OfficialApi,
            Source::Curseforge => EvidenceSource::FileMetadata,
            Source::Local => EvidenceSource::LocalDescriptor,
        };
        let declared_mod_id = (source == Source::Local)
            .then(|| declaration.provenance.source_metadata.get("declared_id"))
            .flatten()
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let artifact = match declaration.origin_file {
            Some(file) => Artifact::File(file),
            None => Artifact::Version(declaration.origin),
        };
        let kind = match (&declaration.kind, source) {
            (DependencyKind::Other(raw), Source::Local) if raw == "recommended" => {
                RelationKind::Recommended
            }
            _ => RelationKind::from(&declaration.kind),
        };
        let descriptor = declaration
            .provenance
            .source_metadata
            .get("descriptor")
            .and_then(serde_json::Value::as_str);
        let constraint_syntax = match descriptor {
            Some("fabric.mod.json") => Some(compatibility::versions::Syntax::Fabric),
            Some("quilt.mod.json") => Some(compatibility::versions::Syntax::Quilt),
            Some("META-INF/mods.toml" | "META-INF/neoforge.mods.toml") => {
                Some(compatibility::versions::Syntax::Maven)
            }
            _ => None,
        };
        let side = declaration
            .provenance
            .source_metadata
            .get("declaration")
            .and_then(|value| match descriptor {
                Some("META-INF/mods.toml" | "META-INF/neoforge.mods.toml") => value.get("side"),
                Some("quilt.mod.json") => value.get("environment"),
                _ => None,
            });
        let sides = side.map(|value| match value.as_str() {
            Some("CLIENT" | "client") => vec![compatibility::Side::Client],
            Some("SERVER" | "dedicated_server") => vec![compatibility::Side::Server],
            Some("BOTH" | "*") => vec![compatibility::Side::Client, compatibility::Side::Server],
            _ => Vec::new(),
        });
        let loaders = match descriptor {
            Some("fabric.mod.json") => Some(vec![Loader::Fabric]),
            Some("quilt.mod.json") => Some(vec![Loader::Quilt]),
            Some("META-INF/mods.toml") => Some(vec![Loader::Forge]),
            Some("META-INF/neoforge.mods.toml") => Some(vec![Loader::NeoForge]),
            _ => None,
        };
        Ok(Self {
            origin: RelationOrigin {
                project: project.clone(),
                artifact: Some(artifact),
            },
            target: RelationTarget {
                project: declaration.target_project,
                artifact: declaration.target_version.map(Artifact::Version),
                filename: declaration.filename,
                declared_mod_id,
            },
            kind,
            context: RelationContext {
                version_constraint: declaration.constraint,
                constraint_syntax,
                sides,
                loaders,
                ..RelationContext::default()
            },
            evidence_source,
            evidence_status: EvidenceStatus::Declared,
            provenance: declaration.provenance,
        })
    }
}

#[cfg(test)]
mod evidence_tests;
#[cfg(test)]
mod tests;
