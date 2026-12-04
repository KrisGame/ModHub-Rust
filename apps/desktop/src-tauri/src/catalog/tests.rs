use super::*;
use modhub::providers::{
    Capabilities, Category, Continuation, Dependency, Distribution, File, FileHash, FileId,
    Operation, Page, Pagination, Project, ProviderFuture, SearchRequest, Sort, Version, VersionId,
};
use serde_json::json;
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
    let card = card_from_project(entry.clone());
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
        assert!(card_from_project(entry.clone()).icon_url.is_none());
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
    let (cards, status, _) = collect_page(
        response,
        Source::Modrinth,
        CatalogSort::Downloads,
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
    let (cards, status, _) = collect_page(
        page(vec![project("a", Some(5)), project("b", Some(2))]),
        Source::Modrinth,
        CatalogSort::Downloads,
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
            Box::new(move |update| tx.send(update).is_ok()),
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
