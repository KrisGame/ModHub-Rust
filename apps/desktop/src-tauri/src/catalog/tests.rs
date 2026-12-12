use super::*;
use modhub::providers::{
    Capabilities, Category, Continuation, Dependency, Distribution, File, FileHash, FileId,
    Operation, Page, Pagination, Project, ProviderFuture, SearchRequest, Sort, Version, VersionId,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;

#[test]
fn card_uses_public_bounded_metadata_and_rejects_untrusted_icon_urls() {
    let mut entry = project("example", None);
    entry.kinds = Some(vec![ContentKind::Mod]);
    let fields = &mut entry.provenance.source_metadata;
    fields.insert("author".into(), json!("  Author  "));
    fields.insert(
        "icon_url".into(),
        json!("https://cdn.modrinth.com/data/item/icon.png"),
    );
    let card = card_from_project(&entry);
    assert_eq!(card.author.as_deref(), Some("Author"));
    assert_eq!(card.kind, Some(ContentKind::Mod));
    assert!(card.icon_url.is_some());
    for url in [
        "https://cdn.modrinth.com.example.invalid/icon.png",
        "http://cdn.modrinth.com/icon.png",
        "https://cdn.modrinth.com/icon.png?secret=test",
        "https://user@cdn.modrinth.com/icon.png",
        "https://cdn.modrinth.com:8443/icon.png",
    ] {
        entry
            .provenance
            .source_metadata
            .insert("icon_url".into(), json!(url));
        assert!(card_from_project(&entry).icon_url.is_none());
    }
}

struct Fixture {
    source: Source,
    capabilities: Capabilities,
    plan: Box<dyn Fn(SearchRequest) -> ProviderFuture<'static, Page<Project>> + Send + Sync>,
}

macro_rules! unsupported {
    ($name:ident($($arg:ident: $ty:ty),*) -> $output:ty, $operation:ident) => {
        fn $name(&self, $($arg: $ty,)* _cancel: CancellationToken) -> ProviderFuture<'_, $output> {
            Box::pin(async { Err(SourceError::Unsupported(Operation::$operation)) })
        }
    };
}

impl ContentProvider for Fixture {
    fn source(&self) -> Source {
        self.source
    }
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
    fn search(
        &self,
        request: SearchRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        (self.plan)(request)
    }
    unsupported!(project(_id: ProjectId) -> Project, Project);
    unsupported!(
        versions(_id: ProjectId, _page: PageRequest) -> Page<Version>,
        Versions
    );
    unsupported!(files(_id: VersionId) -> Vec<File>, Files);
    unsupported!(
        dependencies(_id: VersionId) -> Vec<Dependency>,
        Dependencies
    );
    unsupported!(categories() -> Vec<Category>, Categories);
    unsupported!(resolve_hash(_hash: FileHash) -> Vec<File>, ResolveHash);
    unsupported!(
        dependents(_id: ProjectId, _page: PageRequest) -> Page<Project>,
        Dependents
    );
    unsupported!(download_metadata(_id: FileId) -> File, DownloadMetadata);
}

fn fixture(
    source: Source,
    plan: impl Fn(SearchRequest) -> ProviderFuture<'static, Page<Project>> + Send + Sync + 'static,
) -> (Source, Provider) {
    (
        source,
        Ok(Arc::new(Fixture {
            source,
            capabilities: Capabilities {
                operations: vec![Operation::Search],
                content_kinds: vec![],
                search_filters: vec![],
                search_sorts: vec![Sort::Relevance],
                search_pagination: Pagination::Offset {
                    max_offset: None,
                    max_limit: LIMIT,
                },
                version_pagination: Pagination::Unpaged,
                dependent_pagination: Pagination::Unpaged,
                distribution: Distribution::LocalOnly,
            },
            plan: Box::new(plan),
        })),
    )
}

fn page(items: Vec<Project>) -> Page<Project> {
    Page {
        items,
        total: None,
        continuation: Continuation::End,
    }
}

fn project(id: &str, downloads: Option<u32>) -> Project {
    serde_json::from_value(json!({
        "id": {"source": "modrinth", "id": id},
        "title": id,
        "provenance": {"source_metadata": {"downloads": downloads}}
    }))
    .unwrap()
}

fn linked_project(source: Source, number: u32) -> Project {
    let slug = format!("fixture-{number}");
    let time = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    let (id, official_url, metadata) = match source {
        Source::Modrinth => (
            json!({"source":source,"id":slug}),
            None,
            json!({"source_url":format!("https://www.curseforge.com/minecraft/mc-mods/{slug}")}),
        ),
        Source::Curseforge => (
            json!({"source":source,"id":number}),
            Some(format!(
                "https://www.curseforge.com/minecraft/mc-mods/{slug}"
            )),
            json!({"sourceUrl":format!("https://modrinth.com/mod/{slug}")}),
        ),
        Source::Local => unreachable!(),
    };
    serde_json::from_value(json!({
        "id":id, "title":slug, "slug":slug, "kinds":["mod"],
        "provenance":{
            "fetched_at_unix_ms":time as u64,
            "official_url":official_url,
            "source_metadata":metadata
        },
    }))
    .unwrap()
}

#[test]
fn delayed_source_pagination_and_invalidation_publish_atomic_membership() {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let release = Arc::new(Notify::new());
            let calls = Arc::new(AtomicUsize::new(0));
            let catalog = Catalog::with_providers([
                fixture(Source::Modrinth, {
                    let calls = calls.clone();
                    move |_| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Box::pin(async { Ok(page(vec![linked_project(Source::Modrinth, 1)])) })
                    }
                }),
                fixture(Source::Curseforge, {
                    let calls = calls.clone();
                    let release = release.clone();
                    move |request| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        let release = release.clone();
                        Box::pin(async move {
                            let PageRequest::Offset { offset, limit } = request.page else { unreachable!() };
                            let mut result = page(vec![linked_project(Source::Curseforge, if offset == 0 { 2 } else { 1 })]);
                            if offset < 2 {
                                result.continuation = Continuation::Next { page: PageRequest::Offset { offset: offset + 1, limit } };
                            }
                            match offset {
                                0 => release.notified().await,
                                2 => result.items[0].provenance.source_metadata.clear(),
                                _ => {}
                            }
                            Ok(result)
                        })
                    }
                }),
                (Source::Local, Err(SourceError::Disabled)),
            ]);
            let (send, mut recv) = mpsc::unbounded_channel();
            let request_id = Uuid::new_v4();
            catalog.start(Query {
                request_id, query: "fixture".into(),
                sources: vec![Source::Modrinth, Source::Curseforge],
                filters: Filters::default(),
            }, Box::new(move |event| send.send(event).is_ok())).unwrap();
            let Some(Event::Page(first)) = recv.recv().await else { panic!("missing first page") };
            assert_eq!(first.source, Source::Modrinth);
            assert!(matches!(first.outcome, Outcome::Ready { matches: None, .. }));
            release.notify_one();
            let Some(Event::Page(delayed)) = recv.recv().await else { panic!("missing delayed page") };
            assert_eq!(delayed.source, Source::Curseforge);
            assert!(matches!(delayed.outcome, Outcome::Ready { matches: None, .. }));
            assert!(catalog.next(request_id, Source::Curseforge, 2));
            let Some(Event::Page(second)) = recv.recv().await else { panic!("missing second page") };
            assert!(matches!(second.outcome, Outcome::Ready { matches: Some(ref pairs), .. } if pairs.len() == 1));
            assert!(catalog.next(request_id, Source::Curseforge, 3));
            let Some(Event::Page(third)) = recv.recv().await else { panic!("missing third page") };
            assert!(matches!(third.outcome, Outcome::Ready { projects, matches: Some(ref pairs), .. } if projects.is_empty() && pairs.is_empty()));
            assert_eq!(calls.load(Ordering::Relaxed), 4);
            catalog.cancel(request_id);
            assert!(!catalog.next(request_id, Source::Curseforge, 4));
            catalog.shutdown().await;
        }).await.unwrap();
    });
}

#[test]
fn listing_facets_keep_source_values_separate_and_deduplicated() {
    let mut m = linked_project(Source::Modrinth, 1);
    m.game_versions = Some(vec![
        modhub::providers::GameVersion(
            "1.21".to_owned().try_into().unwrap()
        );
        2
    ]);
    m.loaders = Some(vec![Loader::Fabric, Loader::Fabric]);
    let mut c = linked_project(Source::Curseforge, 1);
    let indexes = json!([{"gameVersion":"1.20.1","modLoader":1}]);
    c.provenance
        .source_metadata
        .insert("latestFilesIndexes".into(), indexes.clone());
    c.provenance
        .source_metadata
        .insert("latestEarlyAccessFilesIndexes".into(), indexes);
    let (m, c) = (card_from_project(&m), card_from_project(&c));
    assert_eq!(m.loaders, [Loader::Fabric]);
    assert_eq!(c.loaders, [Loader::Forge]);
    assert_eq!(m.game_versions, ["1.21"]);
    assert_eq!(c.game_versions, ["1.20.1"]);
}

#[test]
fn matching_overhead_for_full_catalog_window() {
    use std::{hint::black_box, time::Instant};

    let pages: Vec<_> = (0..20)
        .flat_map(|index| {
            [Source::Modrinth, Source::Curseforge].map(move |source| {
                (
                    source,
                    (1..=12)
                        .map(|id| linked_project(source, index * 12 + id))
                        .collect::<Vec<_>>(),
                )
            })
        })
        .collect();
    let text = SearchText::new("fixture");
    let mut baseline = Vec::new();
    let mut matching_samples = Vec::new();
    for _ in 0..15 {
        let mut matching = CatalogMatching::new(0);
        let mut seen = HashSet::new();
        let mut confirmed = 0;
        for (source, projects) in &pages {
            let input = page(projects.clone());
            let start = Instant::now();
            let (cards, observed, _, _) = collect_page(
                input,
                *source,
                (CatalogSort::Relevance, &text),
                &mut seen,
                &[],
                1,
            );
            baseline.push(start.elapsed());
            black_box(cards);
            let start = Instant::now();
            confirmed = black_box(matching.observe(&observed)).len();
            matching_samples.push(start.elapsed());
        }
        assert_eq!(confirmed, 240);
    }
    baseline.sort_unstable();
    matching_samples.sort_unstable();
    println!(
        "480 source records, 240 confirmed pairs, 600 page samples: collect p50={:?}, p95={:?}; matching p50={:?}, p95={:?}",
        baseline[300], baseline[570], matching_samples[300], matching_samples[570]
    );
}

#[test]
fn relevance_fixture_reaches_expected_top_result() {
    let cases: &[(&str, &[&str], &str)] = &[
        ("EMI", &["JEI", "REI", "EMI Addons", "EMI"], "EMI"),
        ("JEI", &["EMI", "JEI Integrations", "JEI"], "JEI"),
        ("REI", &["Reimagined", "EMI", "REI"], "REI"),
        ("Sodium", &["Sodium Extra", "Sodium"], "Sodium"),
        ("Iris", &["Iris Addons", "Iris"], "Iris"),
        ("Jade", &["Jade Addons", "Jade"], "Jade"),
        ("AE2", &["AE20", "AE2"], "AE2"),
        ("Create", &["Create: Steam", "Create"], "Create"),
        (
            "  fabric   API ",
            &["API for Fabric Mods", "Fabric API Extras", "Fabric API"],
            "Fabric API",
        ),
        (
            "FABRIC_api",
            &["Fabric API Extras", "Fabric API"],
            "Fabric API",
        ),
        ("cafe\u{301}", &["Cafeteria", "Café"], "Café"),
        ("Е\u{308}ЛКА", &["Ёлка Зимой", "Ёлка"], "Ёлка"),
        ("Soduim", &["Sodium", "Universal Tools"], "Sodium"),
        ("sodum", &["Universal Tools", "Sodium"], "Sodium"),
    ];
    let mut reciprocal = 0.0;
    let mut hits = 0;
    for (query, titles, expected) in cases {
        let mut projects: Vec<_> = titles
            .iter()
            .enumerate()
            .map(|(index, title)| {
                let mut item = project(
                    &index.to_string(),
                    Some(if index == 0 { 900_000 } else { 1 }),
                );
                item.title = (*title).into();
                item
            })
            .collect();
        SearchText::new(query).rank(&mut projects, Source::Modrinth);
        let rank = projects
            .iter()
            .position(|item| item.title == *expected)
            .unwrap()
            + 1;
        reciprocal += 1.0 / rank as f64;
        hits += usize::from(rank == 1);
        assert_eq!(rank, 1, "{query}");
    }
    println!(
        "MRR={:.3}, Hit@1={hits}/{}",
        reciprocal / cases.len() as f64,
        cases.len()
    );
}

#[test]
fn relevance_tiers_prefer_title_then_slug_and_keep_unmatched_provider_order() {
    let mut a = project("a", None);
    a.title = "Popular project".into();
    a.provenance
        .source_metadata
        .insert("follows".into(), json!(999999));
    let mut b = project("b", None);
    b.title = "Different title".into();
    b.slug = Some("cool-id".into());
    let mut c = project("c", None);
    c.title = "Cool ID".into();
    let mut d = project("d", None);
    d.title = "Tools".into();
    d.summary = Some("Adds a cool ID".into());
    let e = project("e", None);
    let mut results = vec![a, e, d, b, c];
    SearchText::new("Cool ID").rank(&mut results, Source::Modrinth);
    assert_eq!(
        results
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        [
            "Cool ID",
            "Different title",
            "Tools",
            "Popular project",
            "e"
        ]
    );
    assert_eq!(SearchText::new(" \tX_Y  - café ").wire(), "X_Y - café");
    let mut short = vec![project("JEI", None), project("REI", None)];
    SearchText::new("SEI").rank(&mut short, Source::Modrinth);
    assert_eq!(short[0].title, "JEI");
    SearchText::new(" ").rank(&mut results, Source::Modrinth);
    assert_eq!(results[0].title, "Cool ID");
}

#[test]
fn relevance_orders_each_page_without_replacing_previously_published_projects() {
    let text = SearchText::new("Sodium");
    let cursor = PageRequest::Offset {
        offset: 2,
        limit: LIMIT,
    };
    let mut seen = HashSet::new();
    let (first, _, next, _) = collect_page(
        Page {
            items: vec![project("Tools", None), project("Sodium Extra", None)],
            total: Some(4),
            continuation: Continuation::Next {
                page: cursor.clone(),
            },
        },
        Source::Modrinth,
        (CatalogSort::Relevance, &text),
        &mut seen,
        &[],
        1,
    );
    assert!(next == PageState::More);
    let (second, _, next, _) = collect_page(
        page(vec![project("Sodium Extra", None), project("Sodium", None)]),
        Source::Modrinth,
        (CatalogSort::Relevance, &text),
        &mut seen,
        &[cursor],
        2,
    );
    assert!(next == PageState::End);
    assert_eq!(
        first
            .into_iter()
            .chain(second)
            .map(|card| card.title)
            .collect::<Vec<_>>(),
        ["Sodium Extra", "Tools", "Sodium"]
    );
}

#[test]
#[ignore = "opt-in local measurement"]
fn measure_relevance() {
    use std::{hint::black_box, time::Instant};
    let query = SearchText::new("soduim");
    for count in [100, 240, 720] {
        let items: Vec<_> = (0..count)
            .map(|id| {
                let mut item = project(&id.to_string(), None);
                item.title = format!(
                    "{} project {id}",
                    if id % 7 == 0 {
                        "Sodium"
                    } else {
                        "General-purpose tools"
                    }
                );
                item.summary =
                    Some("A bounded, synthetic project summary for fixture measurements.".into());
                item
            })
            .collect();
        let mut samples = Vec::new();
        for _ in 0..101 {
            let mut projects = items.clone();
            let started = Instant::now();
            query.rank(black_box(&mut projects), Source::Modrinth);
            samples.push(started.elapsed().as_micros());
            black_box(projects);
        }
        samples.sort_unstable();
        println!("{count}: p50={} us, p95={} us", samples[50], samples[95]);
    }
}

#[test]
fn normalizes_combinations_and_reports_provider_limits() {
    let modrinth = ModrinthProvider::new().unwrap();
    for mode in ["all", "any"] {
        let filters: Filters = serde_json::from_value(json!({
            "kind":"mod", "loader":"neo_forge", "gameVersion":"1.21.1", "license":"mit",
            "environment":"client", "sort":"popularity",
            "categories":{"mode":mode,"ids":[{"source":"modrinth","id":"utility"},{"source":"modrinth","id":"technology"}]}
        })).unwrap();
        let request = filters
            .request(Source::Modrinth, modrinth.capabilities(), "")
            .unwrap();
        assert_eq!(request.query, None);
        assert_eq!(request.sort, Sort::Popularity);
        assert_eq!(
            serde_json::to_value(request.categories).unwrap()["mode"],
            mode
        );
        assert!(
            request.loader.is_some() && request.kind.is_some() && request.game_version.is_some()
        );
        assert!(request.license.is_some() && request.environment.is_some());
        assert!(matches!(
            filters.request(Source::Curseforge, modrinth.capabilities(), ""),
            Err(SourceError::Unsupported(_))
        ));
    }
    let filters: Filters = serde_json::from_value(json!({"loader":"fabric"})).unwrap();
    assert!(matches!(
        filters.request(Source::Curseforge, modrinth.capabilities(), ""),
        Err(SourceError::Unsupported(_))
    ));
}

#[test]
fn sorts_known_values_then_missing_with_provider_id_ties_and_skips_duplicates() {
    let mut seen = HashSet::new();
    let next = PageRequest::Offset {
        offset: 4,
        limit: LIMIT,
    };
    let response = Page {
        items: vec![
            project("c", Some(5)),
            project("missing", None),
            project("a", Some(5)),
            project("a", Some(5)),
        ],
        total: Some(5),
        continuation: Continuation::Next { page: next.clone() },
    };
    let (cards, _, status, _) = collect_page(
        response,
        Source::Modrinth,
        (CatalogSort::Downloads, &SearchText::new("missing")),
        &mut seen,
        &[],
        1,
    );
    assert_eq!(
        cards
            .iter()
            .map(|card| card.title.as_str())
            .collect::<Vec<_>>(),
        ["a", "c", "missing"]
    );
    assert!(status == PageState::More);
    let (cards, _, status, _) = collect_page(
        page(vec![project("a", Some(5)), project("b", Some(2))]),
        Source::Modrinth,
        (CatalogSort::Downloads, &SearchText::new("b")),
        &mut seen,
        &[next],
        2,
    );
    assert_eq!(cards[0].title, "b");
    assert_eq!(cards.len(), 1);
    assert!(status == PageState::End);
}

#[test]
fn pages_progress_independently_and_replacement_cancels_page_in_flight() {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let started = Arc::new(Notify::new());
            let dropped = Arc::new(Notify::new());
            let catalog = Catalog::with_providers([
                fixture(Source::Modrinth, {
                    let started = started.clone();
                    let dropped = dropped.clone();
                    move |request| {
                        let (started, dropped) = (started.clone(), dropped.clone());
                        Box::pin(async move {
                            let PageRequest::Offset { offset, limit } = request.page else {
                                unreachable!()
                            };
                            if offset > 0 {
                                let _completion = Completion(dropped);
                                started.notify_one();
                                std::future::pending::<()>().await;
                            }
                            Ok(Page {
                                items: vec![project("a", None)],
                                total: Some(2),
                                continuation: Continuation::Next {
                                    page: PageRequest::Offset { offset: 1, limit },
                                },
                            })
                        })
                    }
                }),
                fixture(Source::Local, |_| Box::pin(async { Ok(page(vec![])) })),
                (Source::Curseforge, Err(SourceError::Disabled)),
            ]);
            let (tx, mut rx) = mpsc::unbounded_channel();
            let id = start(&catalog, "old", &tx);
            for _ in 0..3 {
                assert_eq!(rx.recv().await.unwrap().page, 1);
            }
            assert!(!catalog.next(id, Source::Local, 2));
            assert!(!catalog.next(id, Source::Modrinth, 3));
            assert!(catalog.next(id, Source::Modrinth, 2));
            assert!(!catalog.next(id, Source::Modrinth, 2));
            started.notified().await;
            let latest = start(&catalog, "new", &tx);
            dropped.notified().await;
            assert!(!catalog.next(id, Source::Modrinth, 2));
            for _ in 0..3 {
                assert_eq!(rx.recv().await.unwrap().request_id, latest);
            }
            catalog.shutdown().await;
        })
        .await
        .unwrap();
    });
}

fn start(catalog: &Catalog, text: &str, tx: &mpsc::UnboundedSender<Update>) -> Uuid {
    let request_id = Uuid::new_v4();
    let tx = tx.clone();
    catalog
        .start(
            Query {
                request_id,
                query: text.into(),
                sources: vec![Source::Modrinth, Source::Curseforge, Source::Local],
                filters: Filters::default(),
            },
            Box::new(move |event| match event {
                Event::Page(update) => tx.send(update).is_ok(),
                Event::Matching { .. } => true,
            }),
        )
        .unwrap();
    request_id
}

#[test]
fn partial_results_arrive_while_slow_source_waits_and_its_failure_is_isolated() {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let release = Arc::new(Notify::new());
            let catalog = Catalog::with_providers([
                fixture(Source::Modrinth, |request| {
                    Box::pin(async move {
                        assert_eq!(request.query.as_deref(), Some("test search"));
                        let project = serde_json::from_value(json!({
                            "id": {"source": "modrinth", "id": "test"},
                            "title": "Project",
                            "provenance": {"source_metadata": {}}
                        }))
                        .unwrap();
                        Ok(page(vec![project]))
                    })
                }),
                fixture(Source::Local, {
                    let release = release.clone();
                    move |_| {
                        let release = release.clone();
                        Box::pin(async move {
                            release.notified().await;
                            Err(SourceError::Unavailable)
                        })
                    }
                }),
                (Source::Curseforge, Err(SourceError::Disabled)),
            ]);
            let (tx, mut rx) = mpsc::unbounded_channel();
            let id = start(&catalog, " test  search ", &tx);
            let mut first = HashSet::new();
            for _ in 0..2 {
                let update = rx.recv().await.unwrap();
                assert_eq!(update.request_id, id);
                first.insert(update.source);
                match update.outcome {
                    Outcome::Ready { projects, .. } => assert_eq!(projects[0].title, "Project"),
                    Outcome::Unavailable => assert_eq!(update.source, Source::Curseforge),
                    Outcome::Error { .. } => panic!("unexpected source failure"),
                }
            }
            assert_eq!(first, HashSet::from([Source::Modrinth, Source::Curseforge]));
            release.notify_one();
            let last = serde_json::to_value(rx.recv().await.unwrap()).unwrap();
            assert_eq!(last["source"], "local");
            assert_eq!(last["error"]["code"], "PROVIDER_UNAVAILABLE");
            catalog.shutdown().await;
        })
        .await
        .unwrap();
    });
}

struct Completion(Arc<Notify>);
impl Drop for Completion {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[test]
fn replacement_and_shutdown_drop_in_flight_work_without_publishing_old_results() {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let started = Arc::new(Notify::new());
            let dropped = Arc::new(Notify::new());
            let catalog = Catalog::with_providers([
                fixture(Source::Modrinth, {
                    let started = started.clone();
                    let dropped = dropped.clone();
                    move |request| {
                        let started = started.clone();
                        let dropped = dropped.clone();
                        Box::pin(async move {
                            if request.query.as_deref() != Some("new") {
                                let _completion = Completion(dropped);
                                started.notify_one();
                                std::future::pending::<()>().await;
                            }
                            Ok(page(vec![]))
                        })
                    }
                }),
                (Source::Curseforge, Err(SourceError::Disabled)),
                (Source::Local, Err(SourceError::Disabled)),
            ]);
            let (tx, mut old_rx) = mpsc::unbounded_channel();
            let old = start(&catalog, "old", &tx);
            started.notified().await;
            let (tx, mut rx) = mpsc::unbounded_channel();
            let latest = start(&catalog, "new", &tx);
            catalog.cancel(old);
            dropped.notified().await;
            for _ in 0..3 {
                let update = rx.recv().await.unwrap();
                assert_eq!(update.request_id, latest);
                if update.source == Source::Modrinth {
                    assert!(
                        matches!(update.outcome, Outcome::Ready { projects, .. } if projects.is_empty())
                    );
                }
            }
            while let Ok(update) = old_rx.try_recv() {
                assert_ne!(update.source, Source::Modrinth);
            }
            let (tx, _rx) = mpsc::unbounded_channel();
            start(&catalog, "closing", &tx);
            started.notified().await;
            catalog.shutdown().await;
            dropped.notified().await;
        })
        .await
        .unwrap();
    });
}

#[test]
fn cards_keep_download_counts_scoped_to_the_listing() {
    assert_eq!(card_from_project(&project("a", Some(0))).downloads, Some(0));
    assert_eq!(card_from_project(&project("a", None)).downloads, None);
    let mut other = linked_project(Source::Curseforge, 78);
    other.provenance.source_metadata = serde_json::from_value(
        json!({"downloads": 900, "downloadCount": 17,"category_names":["Tech"]}),
    )
    .unwrap();
    let card = card_from_project(&other);
    assert_eq!(card.downloads, Some(17));
    assert_eq!(card.categories.unwrap(), ["Tech"]);
}
