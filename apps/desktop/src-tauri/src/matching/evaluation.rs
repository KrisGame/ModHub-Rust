//! Pair decisions from observations already collected and verified by the caller.
//! Index hits are discovery context. They supply no identity evidence.

use std::num::{NonZeroU32, NonZeroU64};

use super::{
    Assessment, EvidenceKind, MatchingEvidence, PairAssessment, ProjectPair,
    candidates::{CandidateBatch, KindContext},
};
use crate::providers::{ContentKind, HashAlgorithm};

pub(super) const VERSION: NonZeroU32 = NonZeroU32::new(1).unwrap();
pub(super) const MAX_OBSERVATIONS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rule {
    Contradiction,
    ConflictingSignals,
    DistinctProject,
    VerifiedProjectIdentity,
    CorroboratedRepository,
    InsufficientEvidence,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Evaluation {
    /// Applicable observations in canonical order, with duplicate reports removed.
    /// Their strength and kind distinguish positive, negative and conflicting facts.
    pub assessment: PairAssessment,
    pub rule: Rule,
    pub kind_context: KindContext,
    pub ignored: usize,
    pub needs_review: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum CandidateEvaluation {
    Evaluated {
        result: Evaluation,
        incomplete_index: bool,
    },
    NotSelected {
        incomplete_index: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TooManyObservations;

/// Evaluate only selected pairs. Missing or truncated candidates do not receive
/// an identity verdict. This entry point makes no requests or persistent writes.
pub fn evaluate_candidate(
    batch: &CandidateBatch,
    pair: &ProjectPair,
    revision: NonZeroU64,
    observations: &[MatchingEvidence],
) -> Result<CandidateEvaluation, TooManyObservations> {
    let incomplete_index =
        batch.incomplete_priority || batch.omitted > 0 || !batch.saturated.is_empty();
    let Some(candidate) = batch
        .candidates
        .iter()
        .find(|candidate| candidate.pair == *pair)
    else {
        return Ok(CandidateEvaluation::NotSelected { incomplete_index });
    };
    let result = evaluate(pair, revision, candidate.kinds, observations)?;
    Ok(CandidateEvaluation::Evaluated {
        result,
        incomplete_index,
    })
}

/// Verification flags are assertions made by the evidence collector. Arbitrary
/// user text or a matching URL must not be passed as a verified observation.
pub fn evaluate(
    pair: &ProjectPair,
    revision: NonZeroU64,
    kind_context: KindContext,
    observations: &[MatchingEvidence],
) -> Result<Evaluation, TooManyObservations> {
    if observations.len() > MAX_OBSERVATIONS {
        return Err(TooManyObservations);
    }
    let mut verified = false;
    let mut repository = false;
    let mut artifact = false;
    let mut compatible = kind_context == KindContext::Shared;
    let mut conflict = kind_context == KindContext::Disjoint;
    let mut distinct = false;
    let mut owners_differ = false;
    let mut evidence = Vec::new();
    let mut ignored = 0;
    for observation in observations {
        if !valid(observation, pair) {
            ignored += 1;
            continue;
        }
        let project_scope =
            observation.left.artifact.is_none() && observation.right.artifact.is_none();
        if project_scope {
            match observation.kind {
                EvidenceKind::VerifiedProjectIdentity
                | EvidenceKind::OfficialCrossLink { verified: true } => verified = true,
                EvidenceKind::Repository {
                    project_specific: true,
                } => repository = true,
                EvidenceKind::CompatibleKind => compatible = true,
                EvidenceKind::IncompatibleKind { .. }
                | EvidenceKind::ConflictingCrossLinks
                | EvidenceKind::ConflictingProjectIdentities
                | EvidenceKind::ContradictoryObservations => conflict = true,
                EvidenceKind::Fork | EvidenceKind::AddOn | EvidenceKind::IndependentProject => {
                    distinct = true
                }
                EvidenceKind::DifferentOwners => owners_differ = true,
                _ => {}
            }
        } else if let EvidenceKind::FileHash { digest } = &observation.kind {
            artifact |= digest.algorithm == HashAlgorithm::Sha512;
        }
        evidence.push(canonicalize(observation, pair));
    }
    evidence.sort_unstable();
    evidence.dedup();
    let corroborated = repository && compatible && artifact;
    let (status, rule) = if conflict || ignored != 0 {
        (Assessment::Ambiguous, Rule::Contradiction)
    } else if (verified || corroborated) && (distinct || owners_differ) {
        (Assessment::Ambiguous, Rule::ConflictingSignals)
    } else if distinct {
        (Assessment::Rejected, Rule::DistinctProject)
    } else if owners_differ {
        (Assessment::Ambiguous, Rule::ConflictingSignals)
    } else if verified {
        (Assessment::Confirmed, Rule::VerifiedProjectIdentity)
    } else if corroborated {
        (Assessment::HighConfidence, Rule::CorroboratedRepository)
    } else {
        (Assessment::InsufficientEvidence, Rule::InsufficientEvidence)
    };
    let assessment = PairAssessment {
        pair: pair.clone(),
        algorithm_version: VERSION,
        revision,
        status,
        evidence,
    };
    Ok(Evaluation {
        needs_review: status == Assessment::Ambiguous || assessment.needs_review(),
        assessment,
        rule,
        kind_context,
        ignored,
    })
}

pub(super) fn canonicalize(observation: &MatchingEvidence, pair: &ProjectPair) -> MatchingEvidence {
    let mut canonical = observation.clone();
    if let EvidenceKind::FileHash { digest } = &mut canonical.kind
        && digest
            .digest
            .as_str()
            .bytes()
            .any(|byte| byte.is_ascii_uppercase())
    {
        digest.digest = digest
            .digest
            .as_str()
            .to_ascii_lowercase()
            .try_into()
            .expect("validated hexadecimal digest");
    }
    if canonical.left.project != pair.0 {
        std::mem::swap(&mut canonical.left, &mut canonical.right);
        if let EvidenceKind::IncompatibleKind { left, right } = &mut canonical.kind {
            std::mem::swap(left, right);
        }
    }
    canonical
}

pub(super) fn valid(observation: &MatchingEvidence, pair: &ProjectPair) -> bool {
    observation.applies_to(pair)
        && match &observation.kind {
            EvidenceKind::FileHash { digest } => {
                let hex = digest.digest.as_str();
                let expected = match digest.algorithm {
                    HashAlgorithm::Sha1 => 40,
                    HashAlgorithm::Sha512 => 128,
                    HashAlgorithm::Md5 => 32,
                    HashAlgorithm::Other(_) => return false,
                };
                hex.len() == expected && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            }
            EvidenceKind::IncompatibleKind { left, right } => {
                left != right
                    && !matches!(left, ContentKind::Other(_))
                    && !matches!(right, ContentKind::Other(_))
            }
            _ => true,
        }
}

#[cfg(test)]
mod tests;
