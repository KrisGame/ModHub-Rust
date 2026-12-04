use super::*;
use crate::matching::{
    Artifact, EvidenceOrigin,
    candidates::{Candidate, Reason, Signals, with_candidate_index},
};
use crate::providers::{FileHash, FileId, Project, ProjectId, SourceId, VersionId};
use serde_json::json;
use std::{collections::BTreeSet, time::Instant};

const REVISION: NonZeroU64 = NonZeroU64::new(1).unwrap();

fn pair() -> ProjectPair {
    (
        ProjectId(SourceId::Modrinth("mock".to_owned().try_into().unwrap())),
        ProjectId(SourceId::Curseforge(42.try_into().unwrap())),
    )
        .try_into()
        .unwrap()
}

fn observation(pair: &ProjectPair, kind: EvidenceKind) -> MatchingEvidence {
    let file = matches!(kind, EvidenceKind::FileHash { .. });
    let origin = |project: &ProjectId| EvidenceOrigin {
        project: project.clone(),
        artifact: file.then(|| {
            Artifact::File(FileId {
                version: VersionId(project.0.clone()),
                external_file: "sample.jar".to_owned().try_into().unwrap(),
            })
        }),
        observed_at_unix_ms: None,
    };
    MatchingEvidence {
        kind,
        left: origin(&pair.0),
        right: origin(&pair.1),
    }
}

fn hash(algorithm: HashAlgorithm, digits: usize) -> EvidenceKind {
    EvidenceKind::FileHash {
        digest: FileHash {
            algorithm,
            digest: "a".repeat(digits).try_into().unwrap(),
        },
    }
}

const LINK: EvidenceKind = EvidenceKind::OfficialCrossLink { verified: true };
const REPO: EvidenceKind = EvidenceKind::Repository {
    project_specific: true,
};

struct Fixture {
    name: &'static str,
    same: Option<bool>,
    kinds: KindContext,
    observations: Vec<EvidenceKind>,
    expected: Assessment,
}

fn corpus() -> Vec<Fixture> {
    use Assessment::*;
    use EvidenceKind::*;
    use KindContext::*;
    [
        (
            "cross-platform",
            Some(true),
            Shared,
            vec![LINK, NormalizedTitle],
            Confirmed,
        ),
        (
            "renamed and moved",
            Some(true),
            Shared,
            vec![VerifiedProjectIdentity, AlternativeTitle],
            Confirmed,
        ),
        (
            "different available versions",
            Some(true),
            Shared,
            vec![LINK],
            Confirmed,
        ),
        (
            "corroborated repository",
            Some(true),
            Shared,
            vec![REPO, hash(HashAlgorithm::Sha512, 128)],
            HighConfidence,
        ),
        (
            "same project with incomplete metadata",
            Some(true),
            Unknown,
            vec![NormalizedTitle, Slug],
            InsufficientEvidence,
        ),
        (
            "same title, independent implementation",
            Some(false),
            Shared,
            vec![NormalizedTitle, IndependentProject],
            Rejected,
        ),
        (
            "fork with copied repository and file",
            Some(false),
            Shared,
            vec![REPO, hash(HashAlgorithm::Sha512, 128), Fork],
            Ambiguous,
        ),
        (
            "add-on in same repository",
            Some(false),
            Shared,
            vec![
                Repository {
                    project_specific: false,
                },
                AddOn,
                LocalModId,
            ],
            Rejected,
        ),
        (
            "same verified author, different projects",
            Some(false),
            Shared,
            vec![VerifiedAuthorId, AuthorName, REPO, Description],
            InsufficientEvidence,
        ),
        (
            "monorepo and matching labels",
            Some(false),
            Shared,
            vec![
                Repository {
                    project_specific: false,
                },
                Slug,
                NormalizedTitle,
            ],
            InsufficientEvidence,
        ),
        (
            "copied artifact, two hash algorithms",
            Some(false),
            Shared,
            vec![
                hash(HashAlgorithm::Sha1, 40),
                hash(HashAlgorithm::Sha512, 128),
                CompatibleKind,
            ],
            InsufficientEvidence,
        ),
        (
            "different types with verified link",
            Some(false),
            Disjoint,
            vec![LINK, CompatibleKind, REPO],
            Ambiguous,
        ),
        (
            "correlated text and identity hints",
            None,
            Shared,
            vec![
                NormalizedTitle,
                AlternativeTitle,
                Slug,
                AuthorName,
                Description,
                LocalModId,
                OfficialSite,
                VersionPattern,
                PublicationDate,
            ],
            InsufficientEvidence,
        ),
        (
            "conflicting authoritative mappings",
            None,
            Shared,
            vec![VerifiedProjectIdentity, ConflictingProjectIdentities, REPO],
            Ambiguous,
        ),
        (
            "conflicting official links",
            None,
            Shared,
            vec![LINK, ConflictingCrossLinks],
            Ambiguous,
        ),
        (
            "metadata absent",
            None,
            Unknown,
            vec![],
            InsufficientEvidence,
        ),
        (
            "link in unverified text",
            Some(false),
            Shared,
            vec![OfficialCrossLink { verified: false }, OfficialSite],
            InsufficientEvidence,
        ),
        (
            "different confirmed owners",
            Some(false),
            Shared,
            vec![LINK, DifferentOwners],
            Ambiguous,
        ),
    ]
    .into_iter()
    .map(|(name, same, kinds, observations, expected)| Fixture {
        name,
        same,
        kinds,
        observations,
        expected,
    })
    .collect()
}

#[test]
fn reports_quality_on_labelled_control_pairs() {
    let pair = pair();
    let (mut tp, mut fp, mut miss, mut uncertain, mut confirmed, mut confirmed_correct) =
        (0, 0, 0, 0, 0, 0);
    let suite = corpus();
    for item in &suite {
        let observations: Vec<_> = item
            .observations
            .iter()
            .cloned()
            .map(|kind| observation(&pair, kind))
            .collect();
        let result = evaluate(&pair, REVISION, item.kinds, &observations).unwrap();
        let status = result.assessment.status;
        assert_eq!(status, item.expected, "{}", item.name);
        let positive = matches!(status, Assessment::Confirmed | Assessment::HighConfidence);
        tp += usize::from(positive && item.same == Some(true));
        fp += usize::from(positive && item.same == Some(false));
        miss += usize::from(!positive && item.same == Some(true));
        uncertain += usize::from(matches!(
            status,
            Assessment::InsufficientEvidence | Assessment::Ambiguous
        ));
        confirmed += usize::from(status == Assessment::Confirmed);
        confirmed_correct +=
            usize::from(status == Assessment::Confirmed && item.same == Some(true));
        if item.same != Some(true) {
            assert!(!positive, "{}", item.name);
        }
    }
    let precision = tp as f64 / (tp + fp) as f64;
    let recall = tp as f64 / (tp + miss) as f64;
    println!(
        "pairs={} precision={precision:.3} recall={recall:.3} f1={:.3} fp={fp} fn={miss} uncertainty={uncertain}/{} confirmed={confirmed} confirmed_correct={confirmed_correct}",
        suite.len(),
        2.0 * precision * recall / (precision + recall),
        suite.len()
    );
}

#[test]
fn orientation_order_and_duplicates_do_not_change_decision_or_explanation() {
    let pair = pair();
    let mut observations = vec![
        observation(&pair, LINK),
        observation(
            &pair,
            EvidenceKind::IncompatibleKind {
                left: ContentKind::Mod,
                right: ContentKind::Modpack,
            },
        ),
    ];
    let expected = evaluate(&pair, REVISION, KindContext::Unknown, &observations).unwrap();
    observations.reverse();
    for item in &mut observations {
        std::mem::swap(&mut item.left, &mut item.right);
        if let EvidenceKind::IncompatibleKind { left, right } = &mut item.kind {
            std::mem::swap(left, right);
        }
    }
    observations.push(observations[0].clone());
    assert_eq!(
        evaluate(&pair, REVISION, KindContext::Unknown, &observations).unwrap(),
        expected
    );
    assert_eq!(expected.rule, Rule::Contradiction);
    assert!(expected.needs_review);
}

#[test]
fn repeated_hash_reports_do_not_substitute_for_project_evidence() {
    let pair = pair();
    let sha512 = observation(&pair, hash(HashAlgorithm::Sha512, 128));
    let mut uppercase = sha512.clone();
    let EvidenceKind::FileHash { digest } = &mut uppercase.kind else {
        unreachable!();
    };
    digest.digest = digest
        .digest
        .as_str()
        .to_ascii_uppercase()
        .try_into()
        .unwrap();
    let result = evaluate(
        &pair,
        REVISION,
        KindContext::Shared,
        &[
            sha512,
            uppercase,
            observation(&pair, hash(HashAlgorithm::Sha1, 40)),
        ],
    )
    .unwrap();
    assert_eq!(result.assessment.evidence.len(), 2);
    assert_eq!(result.assessment.status, Assessment::InsufficientEvidence);
}

#[test]
fn validates_scope_and_limits_and_exposes_index_incompleteness() {
    let pair = pair();
    let mut batch = CandidateBatch {
        saturated: BTreeSet::from([Reason::FileHash]),
        ..Default::default()
    };
    assert_eq!(
        evaluate_candidate(&batch, &pair, REVISION, &[]).unwrap(),
        CandidateEvaluation::NotSelected {
            incomplete_index: true
        }
    );
    batch.candidates.push(Candidate {
        pair: pair.clone(),
        reasons: BTreeSet::from([Reason::CrossLink, Reason::FileHash]),
        kinds: KindContext::Shared,
    });
    let CandidateEvaluation::Evaluated {
        result,
        incomplete_index,
    } = evaluate_candidate(&batch, &pair, REVISION, &[]).unwrap()
    else {
        panic!("candidate absent")
    };
    assert!(incomplete_index);
    assert_eq!(result.assessment.status, Assessment::InsufficientEvidence);
    let mut artifact_link = observation(&pair, LINK);
    artifact_link.left.artifact = Some(Artifact::Version(VersionId(pair.0.0.clone())));
    assert_eq!(
        evaluate(&pair, REVISION, KindContext::Shared, &[artifact_link])
            .unwrap()
            .assessment
            .status,
        Assessment::InsufficientEvidence
    );
    let malformed = observation(&pair, hash(HashAlgorithm::Sha512, 64));
    let result = evaluate(
        &pair,
        REVISION,
        KindContext::Shared,
        &[malformed, observation(&pair, LINK)],
    )
    .unwrap();
    assert_eq!(result.assessment.status, Assessment::Ambiguous);
    assert_eq!(result.ignored, 1);
    assert_eq!(
        evaluate(
            &pair,
            REVISION,
            KindContext::Shared,
            &vec![observation(&pair, LINK); 257]
        ),
        Err(TooManyObservations)
    );
}

#[test]
#[ignore = "opt-in timing"]
fn measures_evaluation_and_index_pipeline() {
    use std::hint::black_box;
    let pair = pair();
    let suite = corpus();
    let cases: Vec<Vec<_>> = suite
        .iter()
        .map(|item| {
            item.observations
                .iter()
                .cloned()
                .map(|kind| observation(&pair, kind))
                .collect()
        })
        .collect();
    for count in [1, 100, 500, 1000] {
        let mut times = Vec::new();
        for _ in 0..101 {
            let start = Instant::now();
            for index in 0..count {
                let case = index % cases.len();
                black_box(
                    evaluate(black_box(&pair), REVISION, suite[case].kinds, &cases[case]).unwrap(),
                );
            }
            times.push(start.elapsed().as_nanos());
        }
        times.sort_unstable();
        println!("{count} pairs: median={}ns p95={}ns", times[50], times[95]);
    }

    let projects: Vec<Project> = (0..1000)
        .map(|index| {
            let id = if index % 2 == 0 {
                json!({"source":"modrinth","id":index.to_string()})
            } else {
                json!({"source":"curseforge","id":index})
            };
            serde_json::from_value(json!({"id":id, "title":format!("Project {}", index/2),
            "provenance":{"source_metadata":{}}}))
            .unwrap()
        })
        .collect();
    let start = Instant::now();
    let evaluated = with_candidate_index(|index| {
        for project in &projects {
            index.upsert(project, Signals::default()).unwrap();
        }
        let mut count = 0;
        for project in projects.iter().step_by(2) {
            let batch = index.candidates(&project.id).unwrap();
            for candidate in &batch.candidates {
                let observations = [observation(&candidate.pair, EvidenceKind::NormalizedTitle)];
                black_box(
                    evaluate_candidate(&batch, &candidate.pair, REVISION, &observations).unwrap(),
                );
                count += 1;
            }
        }
        count
    });
    assert_eq!(evaluated, 500);
    println!(
        "1000 projects, {evaluated} evaluations: pipeline={}us",
        start.elapsed().as_micros()
    );
}
