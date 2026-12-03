use super::*;
use modhub::providers::{
    Capabilities, Category, Continuation, Dependency, File, FileHash, FileId, Operation, Page,
    Project, ProviderFuture, Version, VersionId,
};
use serde_json::json;
use tokio::sync::mpsc;

struct Fixture {
    source: Source,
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
        unreachable!()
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

fn start(catalog: &Catalog, text: &str, tx: &mpsc::UnboundedSender<Update>) -> Uuid {
    let request_id = Uuid::new_v4();
    let tx = tx.clone();
    catalog
        .start(
            Query {
                request_id,
                query: text.into(),
                sources: vec![Source::Modrinth, Source::Curseforge, Source::Local],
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
                    Outcome::Ready { projects } => assert_eq!(projects[0].title, "Project"),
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
                        matches!(update.outcome, Outcome::Ready { projects } if projects.is_empty())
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
