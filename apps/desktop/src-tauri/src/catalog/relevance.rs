use modhub::providers::{Project, Source};
use unicode_normalization::UnicodeNormalization;

pub(super) struct SearchText {
    wire: String,
    folded: String,
    tokens: Vec<String>,
}

fn clean(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect()
}

fn fold(value: &str) -> String {
    value.to_lowercase().nfc().collect()
}

fn tokens(value: &str) -> impl Iterator<Item = &str> + Clone {
    value
        .split(|ch: char| {
            !ch.is_alphanumeric() && !unicode_normalization::char::is_combining_mark(ch)
        })
        .filter(|token| !token.is_empty())
}

impl SearchText {
    pub(super) fn new(raw: &str) -> Self {
        let wire = clean(raw);
        let folded = fold(&wire);
        let tokens = tokens(&folded).map(str::to_owned).collect();
        Self {
            wire,
            folded,
            tokens,
        }
    }

    pub(super) fn wire(&self) -> &str {
        &self.wire
    }

    pub(super) fn rank(&self, projects: &mut Vec<Project>, source: Source) {
        if self.tokens.is_empty() {
            return;
        }
        let mut ranked: Vec<_> = projects
            .drain(..)
            .enumerate()
            .map(|(index, project)| {
                let tier = self.tier(&project);
                let field = match source {
                    Source::Modrinth => Some("follows"),
                    Source::Curseforge => Some("thumbsUpCount"),
                    Source::Local => None,
                };
                let popularity =
                    field.and_then(|key| project.provenance.source_metadata.get(key)?.as_u64());
                // Preserve provider precedence in blocks of four. Unmatched candidates
                // retain the provider's original order.
                let key = if tier == Match::Provider {
                    (tier, index, std::cmp::Reverse(None), index)
                } else {
                    (tier, index / 4, std::cmp::Reverse(popularity), index)
                };
                (key, project)
            })
            .collect();
        ranked.sort_unstable_by_key(|(key, _)| *key);
        projects.extend(ranked.into_iter().map(|(_, project)| project));
    }

    fn tier(&self, project: &Project) -> Match {
        let title = clean(&project.title);
        let folded = fold(&title);
        let words: Vec<_> = tokens(&folded).collect();
        let slug = project.slug.as_deref().map(|slug| fold(&clean(slug)));
        let same_words =
            |candidate: &str| tokens(candidate).eq(self.tokens.iter().map(String::as_str));
        if title == self.wire {
            Match::ExactTitle
        } else if slug
            .as_deref()
            .is_some_and(|slug| slug == self.folded || same_words(slug))
        {
            Match::ExactSlug
        } else if folded == self.folded || same_words(&folded) {
            Match::EquivalentTitle
        } else if (words.len() >= self.tokens.len()
            && words
                .iter()
                .zip(&self.tokens)
                .all(|(word, query)| *word == query))
            || (self.folded.chars().count() >= 4 && folded.starts_with(&self.folded))
        {
            Match::TitlePrefix
        } else if self
            .tokens
            .iter()
            .all(|word| words.contains(&word.as_str()))
        {
            Match::AllTokens
        } else if self.tokens.iter().any(|word| {
            words.contains(&word.as_str()) || (word.chars().count() >= 4 && folded.contains(word))
        }) {
            Match::PartialTitle
        } else if self.tokens.len() == 1
            && (5..=32).contains(&self.tokens[0].chars().count())
            && words.iter().any(|word| one_edit(&self.tokens[0], word))
        {
            Match::Typo
        } else if project.summary.as_deref().is_some_and(|summary| {
            let summary = fold(summary);
            let description = tokens(&summary);
            self.tokens
                .iter()
                .all(|word| description.clone().any(|token| token == word))
        }) {
            Match::Description
        } else {
            Match::Provider
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    ExactTitle,
    ExactSlug,
    EquivalentTitle,
    TitlePrefix,
    AllTokens,
    PartialTitle,
    Typo,
    Description,
    Provider,
}

fn one_edit(a: &str, b: &str) -> bool {
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().take(34).collect();
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    if long.len() - short.len() > 1 {
        return false;
    }
    let mismatch = short
        .iter()
        .zip(long)
        .position(|(a, b)| a != b)
        .unwrap_or(short.len());
    if short.len() < long.len() {
        return short[mismatch..] == long[mismatch + 1..];
    }
    if mismatch == short.len() {
        return false;
    }
    short[mismatch + 1..] == long[mismatch + 1..]
        || (mismatch + 1 < short.len()
            && short[mismatch] == long[mismatch + 1]
            && short[mismatch + 1] == long[mismatch]
            && short[mismatch + 2..] == long[mismatch + 2..])
}
