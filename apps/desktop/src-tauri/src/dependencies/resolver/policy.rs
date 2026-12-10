//! Selection policy for the installation preview.

use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    dependencies::RelationOrigin,
    providers::{ReleaseChannel, curseforge::site_url},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelPolicy {
    #[default]
    ReleaseOnly,
    IncludeBeta,
    IncludeAlpha,
}

impl ChannelPolicy {
    pub(super) fn rank(self, channel: Option<&ReleaseChannel>) -> Option<u8> {
        match channel {
            Some(ReleaseChannel::Release) => Some(0),
            Some(ReleaseChannel::Beta) if self != Self::ReleaseOnly => Some(1),
            Some(ReleaseChannel::Alpha) if self == Self::IncludeAlpha => Some(2),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstallationPolicy {
    pub channels: ChannelPolicy,
    /// None trusts the registered sources. An empty set excludes all sources.
    pub allowed_sources: Option<BTreeSet<Source>>,
    /// A tie-break within equivalent compatibility and access states.
    pub preferred_source: Option<Source>,
    /// Applies to unpinned project dependencies and root alternatives with confirmed membership.
    pub allow_source_alternatives: bool,
    /// Keep already-installed compatible files unless the user policy explicitly requests replacement.
    pub replace_compatible_installed: bool,
}

impl InstallationPolicy {
    pub(super) fn permits(&self, source: Source) -> bool {
        self.allowed_sources
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&source))
    }

    pub(super) fn check(&self, version: &Version) -> Result<(), Problem> {
        let source = version.project.0.source();
        if !self.permits(source) {
            return Err(Problem::SourceExcluded(source));
        }
        if self.channels.rank(version.channel.as_ref()).is_none()
            && !(source == Source::Local && version.channel.is_none())
        {
            return Err(Problem::ChannelExcluded(version.channel.clone()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RelationshipChoice {
    pub origin: RelationOrigin,
    pub target: RelationTarget,
    pub kind: RelationKind,
    pub context: RelationContext,
}

impl From<&AssessedRelationship> for RelationshipChoice {
    fn from(row: &AssessedRelationship) -> Self {
        Self {
            origin: row.origin.clone(),
            target: row.target.clone(),
            kind: row.kind.clone(),
            context: row.context.clone(),
        }
    }
}

impl RelationshipChoice {
    pub(super) fn matches(&self, row: &AssessedRelationship) -> bool {
        self.origin == row.origin
            && self.target == row.target
            && self.kind == row.kind
            && self.context == row.context
    }
}

pub(super) fn selectable(row: &AssessedRelationship, role: EdgeRole) -> bool {
    if row.target.project.is_none() && row.target.artifact.is_none()
        || row.identity_reason.as_deref() == Some("ambiguous_title")
        || matches!(
            row.kind_status,
            EvidenceStatus::Unknown | EvidenceStatus::Contradictory
        )
    {
        return false;
    }
    match role {
        EdgeRole::Advisory => {
            matches!(row.kind, RelationKind::Optional | RelationKind::Recommended)
        }
        EdgeRole::Inferred => {
            matches!(
                row.kind,
                RelationKind::Required
                    | RelationKind::Optional
                    | RelationKind::Recommended
                    | RelationKind::Addon
            ) && row.existence == EvidenceStatus::Inferred
        }
        _ => false,
    }
}

#[derive(Clone, Copy)]
pub(super) struct PolicyContext<'a> {
    pub settings: &'a InstallationPolicy,
    pub choices: &'a BTreeSet<RelationshipChoice>,
    pub forced: Option<(&'a ProjectIdentity, &'a Selection)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualReason {
    DistributionRestricted,
    SourcePolicyUnverified,
    DirectUrlMissing,
    DirectUrlRejected,
    AutomaticDownloadUnavailable,
}

pub(super) fn manual_route(file: &File) -> Option<(String, ManualReason)> {
    let DownloadAccess::Manual { official_url } = &file.download else {
        return None;
    };
    if file.id.version.0.source() != Source::Curseforge
        || access_reason(file) == Some("unavailable")
        || official_url.len() > 2_048
        || official_url.contains('\\')
        || official_url.chars().any(char::is_control)
    {
        return None;
    }
    let canonical = site_url(official_url)?;
    if canonical.len() > 2_048 || canonical.ends_with("/minecraft/") {
        return None;
    }
    let reason = match access_reason(file) {
        Some("distribution_restricted") => ManualReason::DistributionRestricted,
        Some("unknown") => ManualReason::SourcePolicyUnverified,
        Some("missing_url") => ManualReason::DirectUrlMissing,
        Some("untrusted_url") => ManualReason::DirectUrlRejected,
        _ => ManualReason::AutomaticDownloadUnavailable,
    };
    Some((canonical, reason))
}

pub(super) fn access_reason(file: &File) -> Option<&str> {
    file.provenance
        .source_metadata
        .get("download_reason")?
        .as_str()
}

pub(super) fn access_problem(file: &File) -> Problem {
    match (access_reason(file), &file.download) {
        (Some("unavailable"), _) => Problem::FileUnavailable,
        (Some("unknown"), _) | (_, DownloadAccess::Unknown) => Problem::DownloadAccessUnknown,
        (_, DownloadAccess::Blocked | DownloadAccess::Manual { .. }) => {
            Problem::AutomaticDownloadForbidden
        }
        _ => Problem::FileUnavailable,
    }
}

impl Pass<'_, '_, '_> {
    pub(super) fn check_source_policy(&self, source: Source) -> Result<(), Problem> {
        self.policy.map_or(Ok(()), |policy| {
            policy
                .settings
                .permits(source)
                .then_some(())
                .ok_or(Problem::SourceExcluded(source))
        })
    }

    pub(super) fn check_policy(&self, version: &Version) -> Result<(), Problem> {
        self.policy
            .map_or(Ok(()), |policy| policy.settings.check(version))
    }

    pub(super) fn has_download_route(&self, file: &File) -> bool {
        matches!(file.download, DownloadAccess::Direct { .. })
            || (self.policy.is_some() && manual_route(file).is_some())
    }

    pub(super) async fn resolve_policy_target(
        &mut self,
        project: &ProjectId,
        target: &RelationTarget,
        constraint: Option<VersionRequirement<'_>>,
    ) -> Result<Node, Problem> {
        let policy = self.policy.expect("preview policy").settings;
        let identity = self.identity(project)?;
        let allow_other =
            policy.allow_source_alternatives && constraint.is_none() && target.filename.is_none();
        let mut projects = vec![project];
        if allow_other && let ProjectIdentity::Canonical(id) = identity {
            projects.extend(self.identities.iter().filter_map(|(&member, &canonical)| {
                (member != project && canonical == Some(id)).then_some(member)
            }));
        }
        let source_rank = |candidate: &ProjectId| {
            (
                policy
                    .preferred_source
                    .is_some_and(|source| candidate.0.source() != source),
                candidate != project,
            )
        };
        projects.sort_by_key(|candidate| source_rank(candidate));
        let mut best = None;
        let mut failure: Option<(u8, Problem)> = None;
        for candidate in projects {
            let source = candidate.0.source();
            if !policy.permits(source) {
                record_failure(&mut failure, 1, Problem::SourceExcluded(source));
                continue;
            }
            let versions = match self.metadata.versions(candidate).await {
                Ok(versions) => versions,
                Err(problem @ (Problem::Limit(_) | Problem::Provider(SourceError::Cancelled))) => {
                    return Err(problem);
                }
                Err(problem) => {
                    record_failure(&mut failure, 8, problem);
                    continue;
                }
            };
            let mut versions: Vec<_> = versions.iter().collect();
            // The snapshot already sorts by publication and ID within each channel.
            versions.sort_by_key(|version| {
                policy
                    .channels
                    .rank(version.channel.as_ref())
                    .unwrap_or(u8::MAX)
            });
            for version in versions {
                if self.metadata.cancel.is_cancelled() {
                    return Err(Problem::Provider(SourceError::Cancelled));
                }
                if Instant::now() >= self.metadata.deadline {
                    return Err(Problem::Limit(Limit::Time));
                }
                if let Err(problem) = self.check_version_compatibility(version) {
                    record_failure(&mut failure, 2, problem);
                    continue;
                }
                if let Err(problem) = self.check_constraint(version, constraint) {
                    let stage = match &problem {
                        Problem::VersionConstraint {
                            verdict: Verdict::Unsupported | Verdict::MissingVersion,
                            ..
                        }
                        | Problem::UnsupportedConstraint => 4,
                        _ => 3,
                    };
                    record_failure(&mut failure, stage, problem);
                    continue;
                }
                if let Err(problem) = self.check_policy(version) {
                    record_failure(&mut failure, 5, problem);
                    continue;
                }
                let selection = Selection {
                    project: candidate.clone(),
                    version: version.id.clone(),
                    file: None,
                };
                match self
                    .resolve_selection(&selection, target.filename.as_deref(), constraint)
                    .await
                {
                    Ok(node) => {
                        let file = self
                            .metadata
                            .cached_file(&node.file)
                            .expect("resolved file is cached");
                        let version = self
                            .metadata
                            .cached_version(&node.version)
                            .expect("resolved version is cached");
                        let (inputs, environment) = self.context.expect("preview compatibility");
                        let state =
                            super::compatibility::version_assessment(version, inputs, environment)
                                .state
                                .max(self.file_assessment(&node.file).state);
                        let manual = !matches!(file.download, DownloadAccess::Direct { .. });
                        let rank = (
                            state,
                            manual,
                            source_rank(candidate),
                            policy
                                .channels
                                .rank(version.channel.as_ref())
                                .unwrap_or(u8::MAX),
                        );
                        if best.as_ref().is_none_or(|(previous, _)| rank < *previous) {
                            if !manual && state == State::CompatibleMetadata {
                                // A listed channel and the authoritative details can differ.
                                // Keep ranking against the authoritative channel below.
                                if rank.3 == 0 || version.channel.is_none() {
                                    return Ok(node);
                                }
                            }
                            best = Some((rank, node));
                        }
                    }
                    Err(
                        problem @ (Problem::Limit(_) | Problem::Provider(SourceError::Cancelled)),
                    ) => {
                        return Err(problem);
                    }
                    Err(problem) => {
                        record_failure(&mut failure, selection_failure_stage(&problem), problem);
                    }
                }
            }
            if best
                .as_ref()
                .is_some_and(|(rank, _)| rank.0 == State::CompatibleMetadata && !rank.1)
            {
                break;
            }
        }
        best.map(|(_, node)| node)
            .ok_or_else(|| failure.map_or(Problem::MissingVersion, |(_, problem)| problem))
    }
}

fn record_failure(failure: &mut Option<(u8, Problem)>, stage: u8, problem: Problem) {
    if failure.as_ref().is_none_or(|(prev, _)| stage > *prev) {
        *failure = Some((stage, problem));
    }
}

fn selection_failure_stage(problem: &Problem) -> u8 {
    match problem {
        Problem::Provider(_) | Problem::IncompleteVersionList | Problem::AmbiguousIdentity => 8,
        Problem::FileUnavailable
        | Problem::AutomaticDownloadForbidden
        | Problem::DownloadAccessUnknown => 7,
        Problem::MissingFile | Problem::AmbiguousFile | Problem::ArtifactCompatibility(_) => 6,
        Problem::ChannelExcluded(_) => 5,
        Problem::VersionConstraint {
            verdict: Verdict::Unsupported | Verdict::MissingVersion,
            ..
        }
        | Problem::UnsupportedConstraint => 4,
        Problem::VersionConstraint { .. } => 3,
        Problem::SourceExcluded(_) => 1,
        _ => 2,
    }
}
