//! Search-scoped reconciliation of public project listings.

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroU64,
    time::Duration,
};

use serde::Serialize;
use uuid::Uuid;

use super::{
    Assessment, CanonicalIdentity, CanonicalProjectId, EvidenceKind, EvidenceOrigin,
    MatchingEvidence, ProjectPair,
    candidates::{CandidateIndex, KindContext, Signals},
    evaluation::{Evaluation, evaluate},
};
use crate::{
    providers::{ContentKind, Project, ProjectId, Source},
    text::{fold, tokens},
};

pub const LIFETIME: Duration = Duration::from_secs(3_600);

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Membership {
    canonical_id: CanonicalProjectId,
    /// Primary listing first, independently of arrival order.
    projects: BTreeSet<ProjectId>,
}

impl Membership {
    pub(crate) fn projects(&self) -> impl Iterator<Item = &ProjectId> {
        self.projects.iter()
    }

    /// Resolve only members of this confirmed search-scoped group.
    pub fn canonical_for(&self, project: &ProjectId) -> Option<CanonicalProjectId> {
        self.projects.contains(project).then_some(self.canonical_id)
    }
}

pub struct CatalogMatching {
    index: CandidateIndex,
    listings: HashMap<ProjectId, Listing>,
    confirmed: HashMap<ProjectPair, Evaluation>,
    started_ms: u64,
    revision: NonZeroU64,
}

#[derive(PartialEq, Eq)]
struct Listing {
    slot: CanonicalProjectId,
    arrival: NonZeroU64,
    observed_ms: Option<u64>,
    own: Option<String>,
    outgoing: BTreeSet<String>,
    title: String,
    primary_kind: Option<ContentKind>,
    distinctions: BTreeSet<&'static str>,
}

impl CatalogMatching {
    pub fn new(started_ms: u64) -> Self {
        Self {
            index: CandidateIndex::new(),
            listings: HashMap::new(),
            confirmed: HashMap::new(),
            started_ms,
            revision: NonZeroU64::MIN,
        }
    }

    pub fn observe(&mut self, page: &[Project]) -> Vec<Membership> {
        for project in page {
            // Local paths and derivations from local artifacts are deliberately
            // absent from the catalog's remote-evidence collector.
            if project.id.0.source() == Source::Local {
                continue;
            }
            self.revision = self.revision.checked_add(1).unwrap();
            let existing = self.listings.get(&project.id);
            let title = if project.title.len() <= 512 {
                fold(project.title.trim())
            } else {
                String::new()
            };
            let distinctions = distinctions(&title, project.slug.as_deref());
            let listing = Listing {
                slot: existing.map_or_else(|| Uuid::new_v4().try_into().unwrap(), |old| old.slot),
                arrival: existing.map_or(self.revision, |old| old.arrival),
                observed_ms: project
                    .provenance
                    .fetched_at_unix_ms
                    .filter(|&time| time >= self.started_ms),
                own: project_url(project),
                outgoing: outgoing_urls(project),
                title,
                primary_kind: project
                    .kinds
                    .as_ref()
                    .and_then(|kinds| kinds.first())
                    .filter(|kind| !matches!(kind, ContentKind::Other(_)))
                    .cloned(),
                distinctions,
            };
            if existing == Some(&listing) {
                continue;
            }
            self.confirmed.retain(|pair, _| !pair.contains(&project.id));
            let sites: Vec<_> = listing
                .own
                .iter()
                .chain(&listing.outgoing)
                .map(String::as_str)
                .collect();
            self.index.remove(&project.id);
            let indexed = self.index.upsert(
                project,
                Signals {
                    sites: &sites,
                    ..Signals::default()
                },
            );
            self.listings.insert(project.id.clone(), listing);
            if indexed.is_err() {
                continue;
            }
            let Ok(batch) = self.index.candidates(&project.id) else {
                continue;
            };
            for candidate in batch.candidates {
                let (left, right) = candidate.pair.projects();
                let observations = observations(
                    left,
                    right,
                    &self.listings[left],
                    &self.listings[right],
                    candidate.kinds,
                );
                let result = evaluate(
                    &candidate.pair,
                    self.revision,
                    candidate.kinds,
                    &observations,
                )
                .expect("catalog observations are bounded");
                if can_merge(&result) {
                    self.confirmed.insert(candidate.pair, result);
                }
            }
        }
        self.memberships()
    }

    fn memberships(&self) -> Vec<Membership> {
        if self.confirmed.is_empty() {
            return Vec::new();
        }
        let mut owners = HashMap::<_, usize>::new();
        for url in self
            .listings
            .values()
            .filter_map(|listing| listing.own.as_ref())
        {
            *owners.entry(url).or_default() += 1;
        }
        let mut groups: Vec<_> = self
            .confirmed
            .values()
            .filter_map(|result| {
                let (left, right) = result.assessment.pair.projects();
                let first = &self.listings[left];
                let second = &self.listings[right];
                // Exact reciprocal singleton URLs and unique owners imply
                // disjoint pairs, including when another page claims an alias.
                if owners[first.own.as_ref()?] != 1 || owners[second.own.as_ref()?] != 1 {
                    return None;
                }
                let slot = if first.arrival < second.arrival {
                    first
                } else {
                    second
                };
                let identity = CanonicalIdentity {
                    id: slot.slot,
                    revision: result.assessment.revision,
                    projects: BTreeSet::from([left.clone(), right.clone()]),
                };
                Some((
                    slot.arrival,
                    Membership {
                        canonical_id: identity.id,
                        projects: identity.projects,
                    },
                ))
            })
            .collect();
        groups.sort_unstable_by_key(|(arrival, _)| *arrival);
        groups
            .into_iter()
            .map(|(_, membership)| membership)
            .collect()
    }
}

fn can_merge(result: &Evaluation) -> bool {
    result.assessment.status == Assessment::Confirmed && !result.needs_review
}

fn distinctions(title: &str, slug: Option<&str>) -> BTreeSet<&'static str> {
    let slug = fold(slug.filter(|slug| slug_valid(slug)).unwrap_or_default());
    tokens(title)
        .chain(tokens(&slug))
        .filter_map(|word| match word {
            "fork" => Some("fork"),
            "port" | "unofficial" => Some("port"),
            "addon" | "addons" | "integration" | "integrations" => Some("addon"),
            _ => None,
        })
        .collect()
}

fn observations(
    left: &ProjectId,
    right: &ProjectId,
    a: &Listing,
    b: &Listing,
    kinds: KindContext,
) -> Vec<MatchingEvidence> {
    let origin = |project: &ProjectId, observed_at_unix_ms| EvidenceOrigin {
        project: project.clone(),
        artifact: None,
        observed_at_unix_ms,
    };
    let evidence = |kind| MatchingEvidence {
        kind,
        left: origin(left, a.observed_ms),
        right: origin(right, b.observed_ms),
    };
    let mut result = Vec::new();
    if !a.title.is_empty() && a.title == b.title {
        result.push(evidence(EvidenceKind::NormalizedTitle));
    }
    let (Some(a_url), Some(b_url)) = (&a.own, &b.own) else {
        return result;
    };
    if a.outgoing.contains(b_url) && b.outgoing.contains(a_url) {
        if a.outgoing.len() != 1 || b.outgoing.len() != 1 {
            result.push(evidence(EvidenceKind::ConflictingCrossLinks));
        } else if a.distinctions != b.distinctions {
            result.push(evidence(EvidenceKind::IndependentProject));
        } else if kinds == KindContext::Shared
            && a.primary_kind == b.primary_kind
            && !result.is_empty()
            && a.observed_ms.is_some()
            && b.observed_ms.is_some()
        {
            result.push(evidence(EvidenceKind::OfficialCrossLink { verified: true }));
        }
    }
    result
}

pub(crate) fn project_url(project: &Project) -> Option<String> {
    let slug = project.slug.as_deref()?;
    let kind = project.kinds.as_ref()?.first()?;
    let source = project.id.0.source();
    let route = match (source, kind) {
        (Source::Modrinth, ContentKind::Mod) => "mod",
        (Source::Modrinth, ContentKind::Modpack) => "modpack",
        (Source::Modrinth, ContentKind::ResourcePack) => "resourcepack",
        (Source::Modrinth, ContentKind::ShaderPack) => "shader",
        (Source::Modrinth, ContentKind::DataPack) => "datapack",
        (Source::Curseforge, ContentKind::Mod) => "mc-mods",
        (Source::Curseforge, ContentKind::Modpack) => "modpacks",
        (Source::Curseforge, ContentKind::ResourcePack) => "texture-packs",
        (Source::Curseforge, ContentKind::ShaderPack) => "shaders",
        (Source::Curseforge, ContentKind::DataPack) => "data-packs",
        (Source::Curseforge, ContentKind::World) => "worlds",
        _ => return None,
    };
    if !slug_valid(slug) {
        return None;
    }
    match source {
        Source::Modrinth => Some(format!("https://modrinth.com/{route}/{slug}")),
        Source::Curseforge => {
            let expected = format!("https://www.curseforge.com/minecraft/{route}/{slug}");
            let actual = exact_url(project.provenance.official_url.as_deref()?, source)?;
            (expected == actual).then_some(actual)
        }
        Source::Local => None,
    }
}

fn outgoing_urls(project: &Project) -> BTreeSet<String> {
    let (target, fields) = match project.id.0.source() {
        Source::Modrinth => (Source::Curseforge, ["source_url", "wiki_url"]),
        Source::Curseforge => (Source::Modrinth, ["sourceUrl", "wikiUrl"]),
        Source::Local => return BTreeSet::new(),
    };
    fields
        .into_iter()
        .filter_map(|field| {
            exact_url(
                project.provenance.source_metadata.get(field)?.as_str()?,
                target,
            )
        })
        .collect()
}

fn slug_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn exact_url(raw: &str, source: Source) -> Option<String> {
    if raw.len() > 512 {
        return None;
    }
    let raw = raw.strip_prefix("https://")?;
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    let (host, path) = raw.split_once('/')?;
    let segments: Vec<_> = path.split('/').collect();
    let host = match (source, host, segments.as_slice()) {
        (
            Source::Modrinth,
            "modrinth.com" | "www.modrinth.com",
            [
                "mod" | "modpack" | "resourcepack" | "shader" | "datapack",
                slug,
            ],
        ) if slug_valid(slug) => "modrinth.com",
        (
            Source::Curseforge,
            "curseforge.com" | "www.curseforge.com",
            [
                "minecraft",
                "mc-mods" | "modpacks" | "texture-packs" | "shaders" | "data-packs" | "worlds",
                slug,
            ],
        ) if slug_valid(slug) => "www.curseforge.com",
        _ => return None,
    };
    Some(format!("https://{host}/{path}"))
}

#[cfg(test)]
mod tests;
