use super::*;
use crate::providers::{ExternalKey, Provenance, SourceId};

fn project(id: usize, title: &str, cf: bool) -> Project {
    let id = if cf {
        SourceId::Curseforge(u32::try_from(id + 1).unwrap().try_into().unwrap())
    } else {
        SourceId::Modrinth(ExternalKey::try_from(id.to_string()).unwrap())
    };
    Project {
        id: ProjectId(id),
        title: title.into(),
        slug: None,
        summary: None,
        kinds: None,
        categories: None,
        game_versions: None,
        loaders: None,
        license: None,
        provenance: Provenance {
            api_version: None,
            fetched_at_unix_ms: None,
            official_url: None,
            source_metadata: BTreeMap::new(),
        },
    }
}

#[test]
fn unions_reasons_and_handles_conflicts_without_implying_identity() {
    with_candidate_index(|index| {
        let mut a = project(0, "Café Tools", false);
        let mut b = project(1, "CAFE\u{301}_TOOLS", true);
        let c = project(2, "Café Tools Fork", true);
        let addon = project(3, "Café Tools Addon", true);
        let empty = project(4, "", true);
        let same_provider = project(5, "Café Tools", false);
        a.kinds = Some(vec![ContentKind::Mod]);
        b.kinds = Some(vec![ContentKind::ResourcePack]);
        a.slug = Some("cafe-tools".into());
        b.slug = Some("CAFE-TOOLS".into());
        let hash = FileHash {
            algorithm: HashAlgorithm::Sha512,
            digest: "ab".repeat(64).try_into().unwrap(),
        };
        let signals = || Signals {
            hashes: std::slice::from_ref(&hash),
            mod_ids: &["example"],
            author_ids: &[(Source::Modrinth, "author")],
            sites: &["https://example.invalid/tools/"],
            repositories: &["https://example.invalid/repo"],
            ..Default::default()
        };
        index.upsert(&a, signals()).unwrap();
        index
            .upsert(
                &b,
                Signals {
                    cross_links: std::slice::from_ref(&a.id),
                    ..signals()
                },
            )
            .unwrap();
        for item in [&c, &addon, &empty, &same_provider] {
            index.upsert(item, Signals::default()).unwrap();
        }
        let candidates = index.candidates(&a.id).unwrap();
        assert_eq!(candidates.candidates.len(), 3);
        let candidate = &candidates.candidates[0];
        assert_eq!(
            candidate.pair,
            (a.id.clone(), b.id.clone()).try_into().unwrap()
        );
        assert_eq!(candidate.kinds, KindContext::Disjoint);
        assert_eq!(
            candidate.reasons,
            [
                Reason::CrossLink,
                Reason::FileHash,
                Reason::Repository,
                Reason::Site,
                Reason::LocalModId,
                Reason::Title,
                Reason::Slug,
                Reason::AuthorId,
                Reason::TitleToken
            ]
            .into_iter()
            .collect()
        );
        assert!(index.candidates(&empty.id).unwrap().candidates.is_empty());
        b.title = "Renamed entirely".into();
        b.slug = None;
        index
            .upsert(
                &b,
                Signals {
                    cross_links: std::slice::from_ref(&a.id),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            index.candidates(&a.id).unwrap().candidates[0].reasons,
            BTreeSet::from([Reason::CrossLink])
        );
        assert!(index.remove(&b.id));
        assert_eq!(index.candidates(&a.id).unwrap().candidates.len(), 2);
    });
    with_candidate_index(|index| assert!(index.entries.is_empty() && index.postings.is_empty()));
}

#[test]
fn saturated_buckets_and_priority_overflow_are_explicit() {
    with_candidate_index(|index| {
        let a = project(0, "Common Tools", false);
        let candidates = (0..100)
            .map(|id| project(id, "Common Tools", true))
            .collect::<Vec<_>>();
        index.upsert(&a, Signals::default()).unwrap();
        for b in candidates.iter().rev() {
            index
                .upsert(
                    b,
                    Signals {
                        cross_links: std::slice::from_ref(&a.id),
                        repositories: &["https://example.invalid/common"],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        index
            .upsert(
                &a,
                Signals {
                    cross_links: std::slice::from_ref(&candidates[0].id),
                    repositories: &["https://example.invalid/common"],
                    ..Default::default()
                },
            )
            .unwrap();
        let batch = index.candidates(&a.id).unwrap();
        assert!(batch.incomplete_priority);
        assert!(batch.saturated.contains(&Reason::Repository));
        assert!(batch.saturated.contains(&Reason::Title));
        assert_eq!(batch.candidates.len(), 1);
        assert_eq!(
            batch.candidates[0].pair,
            (a.id, candidates[0].id.clone()).try_into().unwrap()
        );
    });
}

fn fixture(count: usize) -> Vec<Project> {
    (0..count)
        .map(|i| {
            // The two providers share one unique slug per known pair. Every title
            // contains the same frequent token and differs between providers.
            let mut item = project(
                i / 2,
                &format!("Shared release{} item{i}", i % 2),
                i % 2 == 1,
            );
            item.slug = Some(format!("fixture-pair-{}", i / 2));
            item
        })
        .collect()
}

#[test]
fn total_cap_keeps_direct_links_first_and_rejected_updates_keep_postings() {
    with_candidate_index(|index| {
        let a = project(0, "Anchor", false);
        let mut ids = Vec::new();
        for id in 0..96 {
            let b = project(id, "", true);
            index
                .upsert(
                    &b,
                    Signals {
                        mod_ids: &[["first", "second", "third"][id / 32]],
                        ..Default::default()
                    },
                )
                .unwrap();
            ids.push(b.id);
        }
        let signals = || Signals {
            cross_links: &ids[95..],
            mod_ids: &["first", "second", "third"],
            ..Default::default()
        };
        index.upsert(&a, signals()).unwrap();
        let before = index.candidates(&a.id).unwrap();
        assert_eq!(before.examined, 96);
        assert_eq!(before.omitted, 32);
        assert!(!before.incomplete_priority);
        assert!(before.candidates[0].reasons.contains(&Reason::CrossLink));
        assert_eq!(
            index.upsert(
                &a,
                Signals {
                    cross_links: &ids,
                    ..Default::default()
                }
            ),
            Err(IndexError::InputLimit)
        );
        assert_eq!(index.candidates(&a.id).unwrap(), before);
    });
}

#[test]
fn measures_candidate_recall_and_work_on_bounded_synthetic_sets() {
    use std::time::Instant;
    for count in [100, 240, 720, 1_000] {
        let projects = fixture(count);
        with_candidate_index(|index| {
            let started = Instant::now();
            for item in &projects {
                index.upsert(item, Signals::default()).unwrap();
            }
            let build = started.elapsed();
            let query = Instant::now();
            let mut found = 0;
            let mut examined = 0;
            let mut hits = 0;
            for pair in projects.as_chunks::<2>().0 {
                let expected =
                    ProjectPair::try_from((pair[0].id.clone(), pair[1].id.clone())).unwrap();
                let matches = index.candidates(&pair[0].id).unwrap();
                found += matches.candidates.len();
                examined += matches.examined;
                hits += usize::from(
                    matches
                        .candidates
                        .iter()
                        .any(|entry| entry.pair == expected),
                );
            }
            let elapsed = query.elapsed();
            assert_eq!(hits, count / 2);
            assert_eq!(found, count / 2);
            if count == 1_000 {
                assert_eq!(
                    index.upsert(&project(count, "overflow", true), Signals::default()),
                    Err(IndexError::Capacity)
                );
            }
            println!(
                "{count}: build={}us query={}us found={found} examined={examined} recall={hits}/{} cross_source_all={}",
                build.as_micros(),
                elapsed.as_micros(),
                count / 2,
                (count / 2).pow(2)
            );
        });
    }
}
