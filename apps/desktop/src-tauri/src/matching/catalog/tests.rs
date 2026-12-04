use super::super::Artifact;
use super::*;
use crate::providers::{ExternalKey, FileHash, FileId, HashAlgorithm, SourceId, VersionId};
use serde_json::json;

fn pair() -> (Project, Project) {
    let m = serde_json::from_value(json!({
        "id": {"source":"modrinth","id":"MrExample"},
        "title":"Example","slug":"example","kinds":["mod"],
        "provenance":{
            "fetched_at_unix_ms":100,
            "source_metadata":{"wiki_url":"https://curseforge.com/minecraft/mc-mods/example"}
        }
    }))
    .unwrap();
    let c = serde_json::from_value(json!({
        "id":{"source":"curseforge","id":123},
        "title":"example","slug":"example","kinds":["mod"],
        "provenance":{
            "fetched_at_unix_ms":100,
            "official_url":"https://www.curseforge.com/minecraft/mc-mods/example/",
            "source_metadata":{"wikiUrl":"https://modrinth.com/mod/example"}
        }
    }))
    .unwrap();
    (m, c)
}

#[test]
fn confirmed_reciprocal_pair_is_stable_and_primary_is_deterministic() {
    let (m, c) = pair();
    let mut matching = CatalogMatching::new(100);
    assert!(matching.observe(std::slice::from_ref(&c)).is_empty());
    let confirmed = matching.observe(std::slice::from_ref(&m));
    assert_eq!(confirmed.len(), 1);
    assert_eq!(
        confirmed[0].projects.iter().collect::<Vec<_>>(),
        [&m.id, &c.id]
    );
    assert_eq!(matching.observe(&[m.clone(), c.clone()]), confirmed);
    assert_ne!(CatalogMatching::new(100).observe(&[m, c]), confirmed);
}

#[test]
fn one_way_links_shared_names_and_shared_repositories_stay_separate() {
    let (mut m, mut c) = pair();
    c.provenance.source_metadata.clear();
    m.provenance.source_metadata.insert(
        "source_url".into(),
        json!("https://github.com/example/example"),
    );
    c.provenance.source_metadata.insert(
        "sourceUrl".into(),
        json!("https://github.com/example/example"),
    );
    c.provenance
        .source_metadata
        .insert("authors".into(), json!([{"id": 7, "name": "Other owner"}]));
    assert!(CatalogMatching::new(100).observe(&[m, c]).is_empty());
}

#[test]
fn high_confidence_and_manual_statuses_cannot_trigger_automatic_merge() {
    let (m, c) = pair();
    let pair = (m.id.clone(), c.id.clone()).try_into().unwrap();
    let origin = |project: &Project, kind: &EvidenceKind| EvidenceOrigin {
        project: project.id.clone(),
        artifact: matches!(kind, EvidenceKind::FileHash { .. }).then(|| {
            Artifact::File(FileId {
                version: VersionId(project.id.0.clone()),
                external_file: ExternalKey::try_from("fixture.jar".to_owned()).unwrap(),
            })
        }),
        observed_at_unix_ms: Some(100),
    };
    let observations = [
        EvidenceKind::Repository {
            project_specific: true,
        },
        EvidenceKind::FileHash {
            digest: FileHash {
                algorithm: HashAlgorithm::Sha512,
                digest: "a".repeat(128).try_into().unwrap(),
            },
        },
    ]
    .into_iter()
    .map(|kind| MatchingEvidence {
        left: origin(&m, &kind),
        right: origin(&c, &kind),
        kind,
    })
    .collect::<Vec<_>>();
    let mut result = evaluate(&pair, NonZeroU64::MIN, KindContext::Shared, &observations).unwrap();
    assert_eq!(result.assessment.status, Assessment::HighConfidence);
    for status in [
        Assessment::HighConfidence,
        Assessment::ManualConfirmed,
        Assessment::ManualRejected,
    ] {
        result.assessment.status = status;
        assert!(!can_merge(&result));
    }
}

#[test]
fn fork_addon_and_port_slugs_block_even_reciprocal_links() {
    for distinct in ["example-fork", "example-addon", "example-port"] {
        let (mut m, mut c) = pair();
        m.slug = Some(distinct.into());
        c.provenance.source_metadata.insert(
            "wikiUrl".into(),
            json!(format!("https://modrinth.com/mod/{distinct}")),
        );
        assert!(CatalogMatching::new(100).observe(&[m, c]).is_empty());
    }
}

#[test]
fn a_second_target_or_duplicate_project_route_never_creates_a_chain() {
    let (m, mut c) = pair();
    let mut other = m.clone();
    other.id.0 = SourceId::Modrinth("Other".to_owned().try_into().unwrap());
    let mut search = CatalogMatching::new(100);
    assert_eq!(search.observe(&[m.clone(), c.clone()]).len(), 1);
    assert!(search.observe(&[other.clone()]).is_empty());

    other.slug = Some("other".into());
    c.provenance
        .source_metadata
        .insert("sourceUrl".into(), json!("https://modrinth.com/mod/other"));
    assert!(search.observe(&[other, c]).is_empty());
}

#[test]
fn incompatible_or_stale_reobservation_splits_and_preserves_original_identity() {
    let (m, c) = pair();
    let mut search = CatalogMatching::new(100);
    let matched = search.observe(&[m.clone(), c.clone()]);
    assert_eq!(matched.len(), 1);
    let mut changed = c.clone();
    changed.kinds = Some(vec![ContentKind::Modpack]);
    changed.provenance.official_url =
        Some("https://www.curseforge.com/minecraft/modpacks/example".into());
    assert!(search.observe(&[changed]).is_empty());
    assert_eq!(search.observe(std::slice::from_ref(&c)), matched);
    let mut stale = m;
    stale.provenance.fetched_at_unix_ms = Some(99);
    assert!(search.observe(&[stale]).is_empty());
}

#[test]
fn only_exact_https_project_roots_are_identity_links() {
    for bad in [
        "http://modrinth.com/mod/example",
        "https://modrinth.com.evil.invalid/mod/example",
        "https://modrinth.com:443/mod/example",
        "https://user@modrinth.com/mod/example",
        "https://modrinth.com/mod/other/../example",
        "https://modrinth.com/mod/example?x=1",
        "https://modrinth.com/mod/example/versions",
    ] {
        assert!(exact_url(bad, Source::Modrinth).is_none(), "{bad}");
    }
}

#[test]
fn oversized_titles_cannot_confirm_via_an_equal_truncated_prefix() {
    let (mut m, mut c) = pair();
    m.title = "a".repeat(513);
    c.title.clone_from(&m.title);
    assert!(CatalogMatching::new(100).observe(&[m, c]).is_empty());
}
