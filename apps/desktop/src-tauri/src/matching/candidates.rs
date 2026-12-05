//! Operation-scoped candidate generation. No I/O or identity decisions.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    providers::{ContentKind, FileHash, HashAlgorithm, Project, ProjectId, Source},
    text::{fold, tokens},
};

use super::ProjectPair;

const MAX_PROJECTS: usize = 1_000;
const MAX_KEYS: usize = 64;
const MAX_BUCKET: usize = 32;
const MAX_CANDIDATES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Reason {
    CrossLink,
    FileHash,
    Repository,
    Site,
    LocalModId,
    Title,
    Slug,
    AuthorId,
    TitleToken,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Key {
    ProjectReference(ProjectId),
    Text(Reason, String),
    Author(Source, String),
}

impl Key {
    fn reason(&self) -> Reason {
        match self {
            Self::ProjectReference(_) => Reason::CrossLink,
            Self::Author(..) => Reason::AuthorId,
            Self::Text(reason, _) => *reason,
        }
    }
}

#[derive(Default)]
pub struct Signals<'a> {
    /// Target IDs already resolved from official project links by the caller.
    pub cross_links: &'a [ProjectId],
    pub hashes: &'a [FileHash],
    /// Explicit IDs from parsed mod descriptors, never filenames or guesses.
    pub mod_ids: &'a [&'a str],
    /// Verified external author IDs scoped to their issuing authority.
    pub author_ids: &'a [(Source, &'a str)],
    pub repositories: &'a [&'a str],
    pub sites: &'a [&'a str],
}

struct Entry {
    keys: BTreeSet<Key>,
    kinds: BTreeSet<ContentKind>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub pair: ProjectPair,
    pub reasons: BTreeSet<Reason>,
    pub kinds: KindContext,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KindContext {
    Shared,
    Disjoint,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexError {
    Capacity,
    InputLimit,
    MissingProject,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct CandidateBatch {
    pub candidates: Vec<Candidate>,
    /// Reasons with at least one source bucket too large to expand.
    pub saturated: BTreeSet<Reason>,
    pub examined: usize,
    pub omitted: usize,
    /// Protected reasons lost to either a source bucket or the total cap.
    pub incomplete_priority: bool,
}

pub struct CandidateIndex {
    entries: BTreeMap<ProjectId, Entry>,
    postings: BTreeMap<Key, BTreeMap<Source, BTreeSet<ProjectId>>>,
}

/// Run one operation over already authorized metadata. The index is borrowed,
/// cannot be retained by the caller, and has no snapshot or serialization API.
pub fn with_candidate_index<R>(operation: impl FnOnce(&mut CandidateIndex) -> R) -> R {
    operation(&mut CandidateIndex::new())
}

impl CandidateIndex {
    pub(crate) fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            postings: BTreeMap::new(),
        }
    }

    pub fn upsert(&mut self, project: &Project, signals: Signals<'_>) -> Result<(), IndexError> {
        if self.entries.len() >= MAX_PROJECTS && !self.entries.contains_key(&project.id) {
            return Err(IndexError::Capacity);
        }
        let entry = keys(project, signals)?;
        self.remove(&project.id);
        for key in &entry.keys {
            self.postings
                .entry(key.clone())
                .or_default()
                .entry(project.id.0.source())
                .or_default()
                .insert(project.id.clone());
        }
        self.entries.insert(project.id.clone(), entry);
        Ok(())
    }

    pub fn remove(&mut self, project: &ProjectId) -> bool {
        let Some(entry) = self.entries.remove(project) else {
            return false;
        };
        for key in entry.keys {
            let sources = self.postings.get_mut(&key).unwrap();
            let ids = sources.get_mut(&project.0.source()).unwrap();
            ids.remove(project);
            if ids.is_empty() {
                sources.remove(&project.0.source());
            }
            if sources.is_empty() {
                self.postings.remove(&key);
            }
        }
        true
    }

    pub fn candidates(&self, project: &ProjectId) -> Result<CandidateBatch, IndexError> {
        let entry = self
            .entries
            .get(project)
            .ok_or(IndexError::MissingProject)?;
        let mut batch = CandidateBatch::default();
        let mut found = BTreeMap::<&ProjectId, BTreeSet<Reason>>::new();
        for key in &entry.keys {
            let reason = key.reason();
            if let Key::ProjectReference(target) = key
                && target != project
                && target.0.source() != project.0.source()
                && self.entries.contains_key(target)
            {
                found.entry(target).or_default().insert(reason);
            }
            if matches!(key, Key::ProjectReference(target) if target != project) {
                continue;
            }
            for (source, ids) in &self.postings[key] {
                if *source == project.0.source() {
                    continue;
                }
                if ids.len() > MAX_BUCKET {
                    batch.saturated.insert(reason);
                    batch.incomplete_priority |= priority(reason);
                    continue;
                }
                for id in ids {
                    found.entry(id).or_default().insert(reason);
                }
            }
        }
        batch.examined = found.len();
        // A saturated posting may still explain a candidate found via another
        // key. Check only the bounded candidate set already discovered.
        if !batch.saturated.is_empty() {
            for (id, reasons) in &mut found {
                reasons.extend(
                    entry
                        .keys
                        .intersection(&self.entries[*id].keys)
                        .filter(|key| !matches!(key, Key::ProjectReference(_)))
                        .map(Key::reason),
                );
            }
        }
        let mut ordered: Vec<_> = found.into_iter().collect();
        ordered.sort_unstable_by(|(a, ar), (b, br)| {
            (*ar.first().unwrap(), a).cmp(&(*br.first().unwrap(), b))
        });
        batch.omitted = ordered.len().saturating_sub(MAX_CANDIDATES);
        batch.incomplete_priority |= ordered
            .iter()
            .skip(MAX_CANDIDATES)
            .any(|(_, reasons)| reasons.iter().copied().any(priority));
        batch.candidates = ordered
            .into_iter()
            .take(MAX_CANDIDATES)
            .map(|(id, reasons)| {
                let other = &self.entries[id].kinds;
                let kinds = if entry.kinds.is_empty() || other.is_empty() {
                    KindContext::Unknown
                } else if entry.kinds.is_disjoint(other) {
                    KindContext::Disjoint
                } else {
                    KindContext::Shared
                };
                Candidate {
                    pair: (project.clone(), id.clone()).try_into().unwrap(),
                    reasons,
                    kinds,
                }
            })
            .collect();
        Ok(batch)
    }

    /// Exact reference lookup includes the origin provider. A saturated posting
    /// cannot produce a unique answer even when a subset of its IDs is known.
    pub(crate) fn reference_ids(
        &self,
        reason: Reason,
        value: &str,
    ) -> Result<impl Iterator<Item = &ProjectId>, IndexError> {
        let sources = self.postings.get(&Key::Text(reason, value.to_owned()));
        if sources
            .is_some_and(|sources| sources.values().map(BTreeSet::len).sum::<usize>() > MAX_BUCKET)
        {
            return Err(IndexError::Capacity);
        }
        Ok(sources
            .into_iter()
            .flat_map(|sources| sources.values().flatten()))
    }
}

fn priority(reason: Reason) -> bool {
    matches!(
        reason,
        Reason::CrossLink | Reason::FileHash | Reason::Repository
    )
}

fn bounded_text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control))
        .then_some(value)
}

fn url_key(value: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(bounded_text(value)?).ok()?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Some(url.into())
}

fn keys(project: &Project, signals: Signals<'_>) -> Result<Entry, IndexError> {
    use crate::providers::SourceId;
    let bounded_id = |id: &ProjectId| match &id.0 {
        SourceId::Modrinth(key) | SourceId::Local(key) => key.as_str().len() <= 128,
        SourceId::Curseforge(_) => true,
    };
    if !bounded_id(&project.id)
        || signals.cross_links.iter().any(|id| !bounded_id(id))
        || [
            signals.cross_links.len(),
            signals.hashes.len(),
            signals.mod_ids.len(),
            signals.author_ids.len(),
            signals.repositories.len(),
            signals.sites.len(),
        ]
        .into_iter()
        .any(|count| count > MAX_KEYS)
    {
        return Err(IndexError::InputLimit);
    }
    let mut keys = BTreeSet::from([Key::ProjectReference(project.id.clone())]);
    keys.extend(
        signals
            .cross_links
            .iter()
            .cloned()
            .map(Key::ProjectReference),
    );
    if let Some(title) = bounded_text(&project.title) {
        let title = fold(title);
        let words: Vec<_> = tokens(&title).collect();
        if !words.is_empty() {
            keys.insert(Key::Text(Reason::Title, words.join(" ")));
            keys.extend(
                words
                    .into_iter()
                    .filter(|word| word.chars().count() >= 3)
                    .map(|word| Key::Text(Reason::TitleToken, word.into())),
            );
        }
    }
    if let Some(slug) = project.slug.as_deref().and_then(bounded_text) {
        keys.insert(Key::Text(Reason::Slug, fold(slug)));
    }
    let fields = &project.provenance.source_metadata;
    if let Some(author) = fields
        .get("author_id")
        .and_then(|value| value.as_str())
        .and_then(bounded_text)
        && project.id.0.source() == Source::Modrinth
    {
        keys.insert(Key::Author(Source::Modrinth, author.into()));
    }
    if project.id.0.source() == Source::Curseforge
        && let Some(authors) = fields.get("authors").and_then(|value| value.as_array())
    {
        if authors.len() > MAX_KEYS {
            return Err(IndexError::InputLimit);
        }
        keys.extend(
            authors
                .iter()
                .filter_map(|author| author.get("id")?.as_u64())
                .filter(|id| *id != 0)
                .map(|id| Key::Author(Source::Curseforge, id.to_string())),
        );
    }
    let repository = fields
        .get(match project.id.0.source() {
            Source::Curseforge => "sourceUrl",
            _ => "source_url",
        })
        .and_then(|value| value.as_str());
    keys.extend(
        signals
            .repositories
            .iter()
            .copied()
            .chain(repository)
            .filter_map(url_key)
            .map(|url| Key::Text(Reason::Repository, url)),
    );
    keys.extend(
        signals
            .sites
            .iter()
            .copied()
            .filter_map(url_key)
            .map(|url| Key::Text(Reason::Site, url)),
    );
    keys.extend(
        signals
            .mod_ids
            .iter()
            .copied()
            .filter_map(bounded_text)
            .map(|id| Key::Text(Reason::LocalModId, id.into())),
    );
    keys.extend(
        signals
            .author_ids
            .iter()
            .filter_map(|(source, id)| bounded_text(id).map(|id| Key::Author(*source, id.into()))),
    );
    for hash in signals.hashes {
        let (prefix, length) = match hash.algorithm {
            HashAlgorithm::Sha1 => ("sha1", 40),
            HashAlgorithm::Sha512 => ("sha512", 128),
            _ => continue,
        };
        let digest = hash.digest.as_str();
        if digest.len() == length && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            keys.insert(Key::Text(
                Reason::FileHash,
                format!("{prefix}:{}", digest.to_ascii_lowercase()),
            ));
        }
    }
    let kinds = project
        .kinds
        .iter()
        .flatten()
        .filter(|kind| !matches!(kind, ContentKind::Other(_)))
        .cloned()
        .collect::<BTreeSet<_>>();
    if keys.len() > MAX_KEYS {
        return Err(IndexError::InputLimit);
    }
    Ok(Entry { keys, kinds })
}

#[cfg(test)]
mod tests;
