use std::{hint::black_box, time::Instant};

use serde_json::{Value, json};

use super::{discovery::DiscoveryCatalog, evaluation::*, *};
use crate::providers::{ContentKind, FileId, Project};

type LabelledDescription<'a> = (&'a str, &'a [(RelationKind, Option<usize>)]);

fn listing(id: Value, title: &str, slug: &str, metadata: Value) -> Project {
    serde_json::from_value(json!({
        "id": id, "title": title, "slug": slug, "kinds": ["mod"],
        "provenance": {"source_metadata": metadata}
    }))
    .unwrap()
}

fn mr(id: &str, title: &str, slug: &str) -> Project {
    listing(
        json!({"source": "modrinth", "id": id}),
        title,
        slug,
        json!({}),
    )
}

fn declarations(from: &Project, to: &Project, version: &str) -> DependencyObservation {
    let id = VersionId(serde_json::from_value(json!({"source":"modrinth","id":version})).unwrap());
    DependencyObservation::from_provider(
        &from.id,
        &id,
        serde_json::from_value(json!({
            "origin": id, "kind": "required", "target_project": to.id,
            "provenance": {"fetched_at_unix_ms": 20, "api_version": "v2", "source_metadata": {}}
        }))
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn synthetic_labelled_discovery_and_latency() {
    use RelationKind::*;
    let subject = mr("patch", "Cataclysmic Combat", "patch");
    let projects = [
        mr("combat", "Better Combat", "better-combat"),
        mr("cataclysm", "L Ender's Cataclysm", "cataclysm"),
        mr("fork", "Better Combat Reforged", "combat-reforged"),
        mr("addon", "Combat Effects", "combat-effects"),
        mr("lookup", "Shared Name", "first"),
        listing(
            json!({"source":"curseforge","id":17}),
            "Shared Name",
            "second",
            json!({}),
        ),
        mr("jei", "Just Enough Items", "jei"),
    ];
    let mut catalog = DiscoveryCatalog::default();
    for project in &projects {
        catalog.observe(project);
    }
    let cases: &[LabelledDescription<'_>] = &[
        (
            "This requires Better Combat and L Ender's Cataclysm.",
            &[(Required, Some(0)), (Required, Some(1))],
        ),
        (
            "Depends on [Better Combat Reforged](https://modrinth.com/mod/combat-reforged).",
            &[(Required, Some(2))],
        ),
        (
            "<p>Optional integration with <a href='https://modrinth.com/mod/combat-effects'>Combat Effects</a></p>",
            &[(Optional, Some(3))],
        ),
        ("Does not require Better Combat.", &[(NotRequired, Some(0))]),
        ("Better Combat is not required.", &[(NotRequired, Some(0))]),
        (
            "I tested this beside Better Combat yesterday.",
            &[(Mention, Some(0))],
        ),
        ("Add-on for Just Enough Items.", &[(Addon, Some(6))]),
        ("This is a fork of Better Combat.", &[(Ambiguous, Some(0))]),
        (
            "Incompatible with Better Combat Reforged.",
            &[(Incompatible, Some(2))],
        ),
        ("Рекомендуем Better Combat.", &[(Recommended, Some(0))]),
        ("Requires Shared Name.", &[(Required, None)]),
        ("Requires Missing Project.", &[(Required, None)]),
        (
            "Requires Better Combat or Combat Effects.",
            &[(Ambiguous, Some(0)), (Ambiguous, Some(3))],
        ),
        ("The sword requires two hands to wield.", &[]),
        (
            "<script>Requires Better Combat</script>\n<!--\nRequires Better Combat\n-->\n> Requires Better Combat\n~~~\nRequires Better Combat\n~~~",
            &[],
        ),
        ("Requires nothing.", &[]),
        (
            "[Better Combat](https://modrinth.com.example.invalid/mod/better-combat)",
            &[(Mention, Some(0))],
        ),
        (
            "Compatibility between L Ender's Cataclysm and Better Combat!",
            &[(Ambiguous, Some(0)), (Ambiguous, Some(1))],
        ),
    ];
    let actionable = |kind: &RelationKind| {
        matches!(
            kind,
            Required | Optional | Incompatible | Addon | Recommended
        )
    };
    let (mut tp, mut fp, mut missed, mut uncertain, mut total) = (0, 0, 0, 0, 0);
    for (text, expected) in cases {
        let rows = evaluate(&catalog.discover(&subject.id, text, Some(10)));
        let label =
            |kind, project: Option<_>| (kind, projects.iter().position(|p| Some(&p.id) == project));
        let actual: Vec<_> = rows
            .iter()
            .map(|row| label(row.kind.clone(), row.target.project.as_ref()))
            .collect();
        for (kind, id) in actual
            .iter()
            .filter(|(kind, id)| actionable(kind) && id.is_some())
        {
            if expected.contains(&(kind.clone(), *id)) {
                tp += 1;
            } else {
                fp += 1;
            }
        }
        missed += expected
            .iter()
            .filter(|(kind, id)| {
                actionable(kind) && id.is_some() && !actual.contains(&(kind.clone(), *id))
            })
            .count();
        uncertain += rows
            .iter()
            .filter(|row| {
                row.target.project.is_none() || row.kind_status == EvidenceStatus::Unknown
            })
            .count();
        total += rows.len();
        assert_eq!(actual.len(), expected.len(), "{text}: {actual:?}");
        assert!(
            expected.iter().all(|want| actual.contains(want)),
            "{text}: {actual:?}"
        );
        assert!(
            rows.iter()
                .all(|row| row.existence != EvidenceStatus::Confirmed
                    && row.kind_status != EvidenceStatus::Confirmed),
            "{text}"
        );
    }
    let precision = tp as f64 / (tp + fp) as f64;
    let recall = tp as f64 / (tp + missed) as f64;
    let mut times: Vec<_> = (0..200)
        .map(|_| {
            let start = Instant::now();
            for (text, _) in cases {
                black_box(evaluate(&catalog.discover(
                    &subject.id,
                    black_box(text),
                    Some(10),
                )));
            }
            start.elapsed().as_micros()
        })
        .collect();
    times.sort_unstable();
    println!(
        "synthetic: {} descriptions, {total} observations, precision={precision:.3}, recall={recall:.3}, FP={fp}, unresolved={uncertain}/{total}, sweep_us p50={} p95={}",
        cases.len(),
        times[100],
        times[190]
    );
}

#[test]
fn structured_evidence_has_separate_existence_and_kind_even_on_conflict() {
    let from = mr("addon", "Addon", "addon");
    let to = mr("lib", "Library", "library");
    let api = declarations(&from, &to, "v1");
    let mut file = api.clone();
    let Some(Artifact::Version(version)) = file.origin.artifact.take() else {
        unreachable!()
    };
    file.origin.artifact = Some(Artifact::File(FileId {
        version,
        external_file: "fixture.jar".to_owned().try_into().unwrap(),
    }));
    file.kind = RelationKind::Incompatible;
    file.evidence_source = EvidenceSource::LocalDescriptor;
    file.provenance
        .source_metadata
        .insert("descriptor".into(), "fabric.mod.json".into());
    let mut newer_api = api.clone();
    newer_api.provenance.fetched_at_unix_ms = Some(30);
    let newer_version = declarations(&from, &to, "v2");
    let rows = evaluate(&[
        api.clone(),
        file.clone(),
        newer_version.clone(),
        newer_api.clone(),
    ]);
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows,
        evaluate(&[newer_api, newer_version.clone(), file.clone(), api.clone()])
    );
    for row in rows {
        assert_eq!(row.existence, EvidenceStatus::Confirmed);
        if row.origin == newer_version.origin {
            assert_eq!(row.kind_status, EvidenceStatus::Confirmed);
        } else {
            assert_eq!(row.kind_status, EvidenceStatus::Contradictory);
            assert_eq!(row.evidence.len(), 2);
            assert!(
                row.evidence
                    .iter()
                    .any(|evidence| evidence.locator.as_deref() == Some("fabric.mod.json"))
            );
        }
    }
    let mut cross_context = api.clone();
    cross_context.context.loaders = Some(vec![Loader::Forge]);
    file.context.loaders = Some(vec![Loader::Fabric]);
    assert!(
        evaluate(&[file, cross_context])
            .iter()
            .all(|row| row.kind_status == EvidenceStatus::Confirmed)
    );
    let mut unknown = api.clone();
    unknown.kind = RelationKind::Unknown("future".into());
    assert_eq!(
        evaluate(&[unknown.clone()])[0].kind_status,
        EvidenceStatus::Unknown
    );
    assert_eq!(evaluate(&[unknown])[0].existence, EvidenceStatus::Confirmed);
    let mut missing = api;
    missing.target.project = None;
    assert_eq!(evaluate(&[missing])[0].existence, EvidenceStatus::Declared);
}

#[test]
fn duplicate_descriptions_and_links_never_confirm_a_relationship() {
    let from = mr("addon", "Addon", "addon");
    let to = mr("lib", "Library", "library");
    let mut catalog = DiscoveryCatalog::default();
    catalog.observe(&to);
    let rows = evaluate(&catalog.discover(&from.id, "Requires [Library](https://modrinth.com/mod/library). Requires [Library](https://modrinth.com/mod/library).", None));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].evidence.len(), 1);
    assert_eq!(rows[0].existence, EvidenceStatus::Inferred);
    assert_eq!(rows[0].kind_status, EvidenceStatus::Inferred);
    let rows =
        evaluate(&catalog.discover(&from.id, "Requires Library. Library is not required.", None));
    assert!(
        rows.iter()
            .all(|row| row.kind_status == EvidenceStatus::Contradictory)
    );
}

#[test]
fn mod_id_lookup_preserves_declared_type_and_unresolved_duplicate_targets() {
    let a = mr("addon", "Addon", "addon");
    let b = mr("lib", "Library", "library");
    let local = |id| {
        listing(
            json!({"source":"local","id":id}),
            "Library",
            "local",
            json!({"descriptors":{"fabric.mod.json":{"id":"fixturelib"}}}),
        )
    };
    let mut observation = declarations(&a, &b, "v1");
    observation.evidence_source = EvidenceSource::LocalDescriptor;
    observation.target = RelationTarget {
        declared_mod_id: Some("fixturelib".into()),
        ..RelationTarget::default()
    };
    let mut catalog = DiscoveryCatalog::default();
    catalog.observe(&local("a"));
    let mut one = observation.clone();
    catalog.bind_descriptor_target(&mut one);
    let rows = evaluate(&[one]);
    assert_eq!(rows[0].target.project, Some(local("a").id));
    assert_eq!(rows[0].existence, EvidenceStatus::Inferred);
    assert_eq!(rows[0].kind_status, EvidenceStatus::Declared);
    catalog.observe(&local("b"));
    catalog.bind_descriptor_target(&mut observation);
    assert!(observation.target.project.is_none());
}

#[test]
fn reverse_results_preserve_scope_and_report_partial_or_unavailable() {
    let source = mr("addon", "Addon", "addon");
    let target = mr("jei", "Just Enough Items", "jei");
    let mut catalog = DiscoveryCatalog::default();
    catalog.observe(&source);
    let mut index = ReverseIndex::default();
    let absent = index.read(&target.id, &catalog, None);
    assert_eq!(absent.coverage, ReverseCoverage::Unavailable);
    assert!(absent.entries.is_empty());
    let observation = declarations(&source, &target, "v1");
    let rows = evaluate(std::slice::from_ref(&observation));
    index.replace(observation.origin.clone(), &rows);
    let reverse = index.read(&target.id, &catalog, None);
    assert_eq!(reverse.coverage, ReverseCoverage::Partial);
    assert_eq!(reverse.entries.len(), 1);
    assert_eq!(reverse.entries[0].observation, rows[0]);
    assert_eq!(reverse.entries[0].origin_kind, Some(ContentKind::Mod));
    let mut inferred = rows[0].clone();
    inferred.existence = EvidenceStatus::Inferred;
    index.replace(observation.origin, &[inferred]);
    let no_match = index.read(&target.id, &catalog, None);
    assert!(no_match.entries.is_empty());
    assert_eq!(no_match.coverage, ReverseCoverage::Partial);
}
