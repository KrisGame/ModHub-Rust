use super::*;
use crate::providers::{ExternalKey, HashAlgorithm, SourceId};
use serde_json::json;

fn project(id: SourceId) -> ProjectId {
    ProjectId(id)
}
fn key(value: &str) -> ExternalKey {
    value.to_owned().try_into().unwrap()
}

#[test]
fn identity_is_namespaced_deterministic_and_independent_of_artifacts() {
    let mr = project(SourceId::Modrinth(key("123")));
    let cf = project(SourceId::Curseforge(123.try_into().unwrap()));
    let local = project(SourceId::Local(key("123")));
    let projects = [mr.clone(), cf.clone(), local]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(projects.len(), 3);
    let pair = ProjectPair::try_from((mr.clone(), cf.clone())).unwrap();
    assert_eq!(pair, ProjectPair::try_from((cf, mr.clone())).unwrap());
    assert!(ProjectPair::try_from((mr.clone(), mr.clone())).is_err());
    let revision = CanonicalIdentity {
        id: "61b28b24-30b1-42b9-b992-f16f091782ab"
            .parse::<Uuid>()
            .unwrap()
            .try_into()
            .unwrap(),
        projects,
        revision: 1.try_into().unwrap(),
    };
    let revised = CanonicalIdentity {
        revision: 2.try_into().unwrap(),
        ..revision.clone()
    };
    assert_eq!(revision.id, revised.id);
    assert_eq!(revision.projects, revised.projects);
    let version = VersionId(mr.0);
    let file = FileId {
        version: version.clone(),
        external_file: key("alpha.jar"),
    };
    assert_ne!(
        serde_json::to_value(Artifact::Version(version)).unwrap(),
        serde_json::to_value(Artifact::File(file)).unwrap()
    );
    assert!(serde_json::from_value::<CanonicalProjectId>(json!(Uuid::nil())).is_err());
}

#[test]
fn evidence_round_trips_and_conflicts_are_pair_specific() {
    let a = project(SourceId::Modrinth(key("a")));
    let b = project(SourceId::Curseforge(42.try_into().unwrap()));
    let c = project(SourceId::Local(key("c")));
    let origin = |project: &ProjectId| EvidenceOrigin {
        project: project.clone(),
        artifact: None,
        observed_at_unix_ms: None,
    };
    let observed = |kind| MatchingEvidence {
        kind,
        left: origin(&a),
        right: origin(&b),
    };
    let mut assessment = PairAssessment {
        pair: ProjectPair::try_from((a.clone(), b.clone())).unwrap(),
        algorithm_version: 1.try_into().unwrap(),
        revision: 1.try_into().unwrap(),
        status: Assessment::InsufficientEvidence,
        evidence: vec![],
    };
    assert!(!assessment.needs_review());
    assert_eq!(
        observed(EvidenceKind::NormalizedTitle).strength(),
        EvidenceStrength::Weak
    );
    assert_eq!(
        observed(EvidenceKind::Repository {
            project_specific: false
        })
        .strength(),
        EvidenceStrength::Weak
    );
    let strong = observed(EvidenceKind::OfficialCrossLink { verified: true });
    assert!(strong.applies_to(&assessment.pair));
    assert_eq!(strong.strength(), EvidenceStrength::Strong);
    assert!(!strong.applies_to(&ProjectPair::try_from((a.clone(), c)).unwrap()));
    let mut hash = observed(EvidenceKind::FileHash {
        digest: FileHash {
            algorithm: HashAlgorithm::Sha512,
            digest: key(&"a".repeat(128)),
        },
    });
    assert!(!hash.applies_to(&assessment.pair));
    for origin in [&mut hash.left, &mut hash.right] {
        origin.artifact = Some(Artifact::File(FileId {
            version: VersionId(origin.project.0.clone()),
            external_file: key("same.jar"),
        }));
    }
    assert!(hash.applies_to(&assessment.pair));
    assert_eq!(hash.strength(), EvidenceStrength::Weak);
    for conflict in [
        EvidenceKind::Fork,
        EvidenceKind::AddOn,
        EvidenceKind::DifferentOwners,
        EvidenceKind::IndependentProject,
        EvidenceKind::ContradictoryObservations,
    ] {
        assessment.status = Assessment::Ambiguous;
        assessment.evidence = vec![
            strong.clone(),
            observed(EvidenceKind::NormalizedTitle),
            observed(conflict),
        ];
        assert!(assessment.needs_review());
        let json = serde_json::to_string(&assessment).unwrap();
        assert_eq!(
            serde_json::from_str::<PairAssessment>(&json).unwrap(),
            assessment
        );
    }
}
