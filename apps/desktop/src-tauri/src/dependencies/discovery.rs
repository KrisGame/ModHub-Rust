//! Bounded, read-only interpretation of descriptions and descriptor IDs.

use std::{collections::BTreeMap, sync::LazyLock};

use regex::{Captures, Regex};

use super::*;
use crate::{
    matching::{
        candidates::{CandidateIndex, Reason, Signals},
        catalog::{exact_url, project_url},
    },
    providers::{ContentKind, Project},
    text::{fold, tokens},
};

const MAX_PROJECTS: usize = 256;
const MAX_TEXT: usize = 16_384;
const MAX_CLAUSES: usize = 128;
const MAX_REFERENCES: usize = 32;
const MAX_NAME_WORDS: usize = 10;

pub struct DiscoveryCatalog {
    index: CandidateIndex,
    projects: BTreeMap<ProjectId, Listing>,
}

struct Listing {
    url: Option<String>,
    kind: Option<ContentKind>,
}

impl Default for DiscoveryCatalog {
    fn default() -> Self {
        Self {
            index: CandidateIndex::new(),
            projects: BTreeMap::new(),
        }
    }
}

impl DiscoveryCatalog {
    pub fn observe(&mut self, project: &Project) {
        if self.projects.len() >= MAX_PROJECTS && !self.projects.contains_key(&project.id) {
            return;
        }
        let mod_ids = if project.id.0.source() == Source::Local {
            descriptor_ids(&project.provenance)
        } else {
            Vec::new()
        };
        if self
            .index
            .upsert(
                project,
                Signals {
                    mod_ids: &mod_ids,
                    ..Signals::default()
                },
            )
            .is_ok()
        {
            self.projects.insert(
                project.id.clone(),
                Listing {
                    url: project_url(project),
                    kind: project
                        .kinds
                        .as_ref()
                        .and_then(|kinds| kinds.first())
                        .cloned(),
                },
            );
        }
    }

    pub fn kind(&self, project: &ProjectId) -> Option<ContentKind> {
        self.projects.get(project)?.kind.clone()
    }

    /// Mod IDs are candidate hints. Two registered files with the same ID
    /// may be different versions, forks, or unrelated projects.
    pub fn bind_descriptor_target(&self, observation: &mut DependencyObservation) {
        if observation.target.project.is_none()
            && let Some(id) = observation.target.declared_mod_id.as_deref()
            && let Ok(ids) = self.index.reference_ids(Reason::LocalModId, id)
            && let Some(project) = unique(ids.filter(|id| *id != &observation.origin.project))
        {
            observation.target.project = Some(project.clone());
            observation.evidence_status = EvidenceStatus::Inferred;
        }
    }

    pub fn discover(
        &self,
        project: &ProjectId,
        description: &str,
        fetched_at_unix_ms: Option<u64>,
    ) -> Vec<DependencyObservation> {
        let description =
            description[..description.floor_char_boundary(MAX_TEXT)].replace('\x1f', " ");
        let mut anchors = Vec::new();
        let clean = HIDDEN.replace_all(&description, "\n");
        let clean = LINKS.replace_all(&clean, |captures: &Captures<'_>| {
            let href = captures
                .name("md_url")
                .or_else(|| captures.name("html_url"))
                .or_else(|| captures.name("bare"))
                .unwrap()
                .as_str();
            let label = captures
                .name("md_label")
                .or_else(|| captures.name("html_label"));
            let trimmed = href.trim_end_matches([',', '.', ';', '!']);
            let Some(url) = official_link(trimmed) else {
                return label.map_or_else(|| " ".into(), |text| text.as_str().to_owned());
            };
            if anchors.len() >= MAX_REFERENCES {
                return " ".into();
            }
            let label = label.map_or_else(
                || url.rsplit('/').next().unwrap().replace(['-', '_'], " "),
                |text| INLINE_TAG.replace_all(text.as_str(), "").into_owned(),
            );
            let marker = format!("\x1f{}\x1f", anchors.len());
            anchors.push((label, url));
            format!("{marker}{}", &href[trimmed.len()..])
        });
        let clean = BLOCK_TAG.replace_all(&clean, "\n");
        let clean = INLINE_TAG.replace_all(&clean, "");
        let clean = clean
            .replace("&amp;", "&")
            .replace("&nbsp;", " ")
            .replace("&#39;", "'")
            .replace("&apos;", "'");
        let mut observations = Vec::new();
        for clause in CLAUSE.split(&clean).take(MAX_CLAUSES) {
            if observations.len() >= MAX_REFERENCES {
                break;
            }
            let clause = clause.trim_matches(|ch: char| ch.is_whitespace() || "*#>-".contains(ch));
            let mut recognized = false;
            for rule in RULES.iter() {
                if let Some(found) = rule.pattern.captures(clause) {
                    let qualified =
                        rule.kind == RelationKind::Required && QUALIFIERS.is_match(&found[1]);
                    let (kind, reason) = if qualified {
                        (RelationKind::Ambiguous, "qualified_requirement")
                    } else {
                        (rule.kind.clone(), rule.reason)
                    };
                    for target in LIST.split(&found[1]).take(8) {
                        if let Some(reference) = self.reference(project, target, &anchors, true) {
                            observations.push(reference.observation(
                                project,
                                kind.clone(),
                                reason,
                                fetched_at_unix_ms,
                            ));
                        }
                    }
                    recognized = true;
                    break;
                }
            }
            if !recognized {
                let words: Vec<_> = clause.split_whitespace().take(64).collect();
                let mut start = 0;
                while start < words.len() && observations.len() < MAX_REFERENCES {
                    let end = (start + MAX_NAME_WORDS).min(words.len());
                    let found = (start + 1..=end).rev().find_map(|end| {
                        self.reference(project, &words[start..end].join(" "), &anchors, false)
                            .map(|reference| (end, reference))
                    });
                    if let Some((end, reference)) = found {
                        observations.push(reference.observation(
                            project,
                            RelationKind::Mention,
                            "mention",
                            fetched_at_unix_ms,
                        ));
                        start = end;
                    } else {
                        start += 1;
                    }
                }
            }
        }
        observations.truncate(MAX_REFERENCES);
        observations
    }

    fn reference(
        &self,
        origin: &ProjectId,
        phrase: &str,
        anchors: &[(String, String)],
        explicit: bool,
    ) -> Option<Reference> {
        let phrase = phrase
            .trim_matches(|ch: char| ch.is_whitespace() || "*_\"'():".contains(ch) || ch == '\x60');
        if let Some((label, url)) = phrase
            .strip_prefix('\x1f')
            .and_then(|marker| marker.strip_suffix('\x1f'))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| anchors.get(index))
        {
            let ids = self
                .projects
                .iter()
                .filter(|(_, listing)| listing.url.as_ref() == Some(url))
                .map(|(id, _)| id);
            let project = unique(ids);
            if project == Some(origin) {
                return None;
            }
            return Some(Reference {
                label: label.chars().take(160).collect(),
                project: project.cloned(),
                url: Some(url.clone()),
                identity: if project.is_some() {
                    "exact_link"
                } else {
                    "unresolved_link"
                },
            });
        }
        let folded = fold(phrase);
        let words: Vec<_> = tokens(&folded).collect();
        if phrase.len() > 160
            || words.is_empty()
            || words.len() > MAX_NAME_WORDS
            || phrase.contains('\x1f')
        {
            return None;
        }
        let key = words.join(" ");
        if matches!(
            key.as_str(),
            "none" | "nothing" | "no mods" | "no other mods" | "ничего"
        ) {
            return None;
        }
        let matched = self.index.reference_ids(Reason::Title, &key);
        let saturated = matched.is_err();
        let mut ids = matched.into_iter().flatten();
        let first = ids.next();
        let ambiguous = saturated || ids.next().is_some();
        if (first == Some(origin) && !ambiguous) || (!explicit && first.is_none() && !saturated) {
            return None;
        }
        Some(Reference {
            label: phrase.into(),
            project: first.filter(|_| !ambiguous).cloned(),
            url: None,
            identity: if ambiguous {
                "ambiguous_title"
            } else if first.is_some() {
                "exact_title"
            } else {
                "unresolved_title"
            },
        })
    }
}

fn unique<'a>(mut ids: impl Iterator<Item = &'a ProjectId>) -> Option<&'a ProjectId> {
    let first = ids.next()?;
    ids.next().is_none().then_some(first)
}

fn descriptor_ids(provenance: &Provenance) -> Vec<&str> {
    let descriptors = provenance.source_metadata.get("descriptors");
    [
        "fabric.mod.json",
        "quilt.mod.json",
        "META-INF/mods.toml",
        "META-INF/neoforge.mods.toml",
    ]
    .into_iter()
    .flat_map(|path| {
        let raw = descriptors.and_then(|descriptors| descriptors.get(path));
        let single = match path {
            "fabric.mod.json" => raw.and_then(|raw| raw["id"].as_str()),
            "quilt.mod.json" => raw.and_then(|raw| raw["quilt_loader"]["id"].as_str()),
            _ => None,
        };
        single.into_iter().chain(
            raw.and_then(|raw| raw["mods"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["modId"].as_str()),
        )
    })
    .take(32)
    .collect()
}

pub(crate) fn official_link(raw: &str) -> Option<String> {
    exact_url(raw, Source::Modrinth).or_else(|| exact_url(raw, Source::Curseforge))
}

pub fn official_dependents_page(project: &Project) -> Option<String> {
    let url = project_url(project)?;
    Some(if project.id.0.source() == Source::Curseforge {
        format!("{url}/relations/dependents")
    } else {
        url
    })
}

struct Reference {
    label: String,
    project: Option<ProjectId>,
    url: Option<String>,
    identity: &'static str,
}

impl Reference {
    fn observation(
        self,
        project: &ProjectId,
        kind: RelationKind,
        rule: &str,
        observed: Option<u64>,
    ) -> DependencyObservation {
        let evidence_source = if self.url.is_some() {
            EvidenceSource::OfficialLink
        } else {
            EvidenceSource::ProjectDescription
        };
        let evidence_status = match kind {
            RelationKind::Mention | RelationKind::NotRequired | RelationKind::Ambiguous => {
                EvidenceStatus::Unknown
            }
            _ => EvidenceStatus::Inferred,
        };
        DependencyObservation {
            origin: RelationOrigin {
                project: project.clone(),
                artifact: None,
            },
            target: RelationTarget {
                project: self.project,
                ..RelationTarget::default()
            },
            kind,
            context: RelationContext::default(),
            evidence_source,
            evidence_status,
            provenance: Provenance {
                api_version: None,
                fetched_at_unix_ms: observed,
                official_url: self.url,
                source_metadata: [
                    ("label".into(), self.label.into()),
                    ("rule".into(), rule.into()),
                    ("identity".into(), self.identity.into()),
                ]
                .into(),
            },
        }
    }
}

struct Rule {
    kind: RelationKind,
    reason: &'static str,
    pattern: Regex,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    [
    (RelationKind::NotRequired, "negated_requirement", r"^(?:(?:this mod|it) )?(?:does not require|doesn't require|does not depend on|no need (?:for|to install)|не требует|не зависит от)\s*[:–-]?\s*(.+)$"),
    (RelationKind::NotRequired, "negated_requirement", r"^(.+?)\s+(?:is not required|isn't required|не требуется)$"),
    (RelationKind::Incompatible, "incompatible", r"^(?:(?:this mod|it) (?:is )?)?(?:incompatible with|not compatible with|conflicts with|несовместим(?:о|а)? с|конфликтует с)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Optional, "optional_integration", r"^(?:optional (?:integration|support)(?: with| for)?|optionally integrates with|необязательная интеграция с)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Optional, "optional_integration", r"^(.+?)\s+(?:is optional|необязателен)$"),
    (RelationKind::Addon, "addon", r"^(?:(?:this is|it is) (?:an? )?)?(?:add[ -]?on for|аддон для|дополнение для)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Recommended, "recommendation", r"^(?:(?:we|i) )?(?:recommends?|recommended(?: mods?)?|рекомендуем|рекомендуется)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Required, "explicit_requirement", r"^(?:(?:this mod|this|it) )?(?:requires|depends on|required (?:mods|dependencies)|требует|зависит от)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Required, "explicit_requirement", r"^(.+?)\s+(?:is required|must be installed|обязателен|требуется)$"),
    (RelationKind::Ambiguous, "compatibility_wording", r"^(?:compatibility (?:with|between)|integrates with|supports|совместимость с|поддерживает)\s*[:–-]?\s*(.+)$"),
    (RelationKind::Ambiguous, "fork_wording", r"^(?:(?:this is|it is) (?:a )?)?fork of\s+(.+)$"),
].into_iter().map(|(kind, reason, pattern)| Rule {
    kind, reason, pattern: Regex::new(&format!("(?i){}", pattern.replace(r"\s*[:–-]?\s*", r"(?:\s*[:–-]\s*|\s+)"))).unwrap(),
}).collect()
});

static HIDDEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?ims)<!--.*?(?:-->|\z)|<(?:script|style|pre|code|blockquote)\b[^>]*>.*?(?:</(?:script|style|pre|code|blockquote)\s*>|\z)|(?:\x60{3}|~~~).*?(?:\x60{3}|~~~|\z)|^\s*>[^\r\n]*"
).unwrap()
});
static LINKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?is)<a\s+[^>]*?href\s*=\s*["'](?P<html_url>https://[^"'\s]+)["'][^>]*>(?P<html_label>[^\r\n]{0,240}?)</a\s*>|\[(?P<md_label>[^\]\r\n]{1,160})\]\((?P<md_url>https://[^)\s]+)\)|(?P<bare>https://[^\s<>()"']+)"#
).unwrap()
});
static BLOCK_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</?(?:p|br|div|li|ul|ol|h[1-6]|tr|hr)\b[^>]*>").unwrap());
static INLINE_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").unwrap());
static CLAUSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[.!?;\r\n]+|\s+(?:but|however|однако|но)\s+").unwrap());
static LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[,;]|\s+(?:and|or|и|или)\s+").unwrap());
static QUALIFIERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b(?:or|if|when|only|unless|except|optionally|depending on|to enable|for optional|или|если|только)\b"
).unwrap()
});
