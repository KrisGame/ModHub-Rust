use super::*;

#[test]
fn concrete_providers_remain_available_when_curseforge_fails() {
    use super::{
        curseforge::CurseForgeProvider,
        http_fixture::{reply, server},
        local::LocalProvider,
        modrinth::ModrinthProvider,
    };
    use std::{num::NonZeroU32, path::PathBuf};

    tauri::async_runtime::block_on(async {
        let timeout = Duration::from_secs(2);
        let (base, curseforge_requests) = server(
            vec![reply(403, "", ""), reply(429, "Retry-After: 30\r\n", "")],
            "v1",
        );
        let (modrinth_base, modrinth_requests) = server(
            vec![reply(
                200,
                "Cache-Control: max-age=60\r\n",
                r#"{"id":"Proj0001","title":"Integration fixture"}"#,
            )],
            "v2",
        );
        assert!(matches!(
            CurseForgeProvider::with_key(base.clone(), timeout, ""),
            Err(SourceError::Disabled)
        ));
        let curseforge =
            CurseForgeProvider::with_key(base, timeout, "integration-fixture-key").unwrap();
        let modrinth = ModrinthProvider::with_base(modrinth_base, timeout).unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("unknown.bin"), b"local fixture").unwrap();
        let token = CancellationToken::new();
        let local = LocalProvider::index(
            LocalProvider::open_root(root.path()).unwrap(),
            vec![PathBuf::from("unknown.bin")],
            token.child_token(),
        )
        .await
        .unwrap();
        let id = ProjectId(SourceId::Modrinth(
            "Proj0001".to_owned().try_into().unwrap(),
        ));
        for expected in [
            SourceError::Forbidden,
            SourceError::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            },
        ] {
            let failed = curseforge
                .categories(token.child_token())
                .await
                .unwrap_err();
            assert_eq!(
                std::mem::discriminant(&failed),
                std::mem::discriminant(&expected)
            );
            let project = modrinth
                .project(id.clone(), token.child_token())
                .await
                .unwrap();
            assert_eq!(project.id.0.source(), Source::Modrinth);
            let page = local
                .search(
                    SearchRequest {
                        query: None,
                        kind: None,
                        categories: None,
                        game_version: None,
                        loader: None,
                        license: None,
                        environment: None,
                        release_channel: None,
                        sort: Sort::Relevance,
                        locale: None,
                        page: PageRequest::Offset {
                            offset: 0,
                            limit: NonZeroU32::MIN,
                        },
                    },
                    token.child_token(),
                )
                .await
                .unwrap();
            assert_eq!(page.items[0].id.0.source(), Source::Local);
        }
        assert_eq!(curseforge_requests.lock().unwrap().len(), 2);
        let requests = modrinth_requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests
                .iter()
                .all(|request| !request.contains("x-api-key"))
        );
    });
}
use serde_json::{json, to_value};

const MODRINTH: &str = include_str!("../../../../../tests/fixtures/providers/modrinth.json");
const CURSEFORGE: &str = include_str!("../../../../../tests/fixtures/providers/curseforge.json");

#[derive(Deserialize)]
struct Fixture {
    project: Project,
    version: Version,
    file: File,
    category: Category,
    dependency: Dependency,
}

fn fixture(data: &str) -> Fixture {
    serde_json::from_str(data).unwrap()
}

fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) {
    assert_eq!(
        serde_json::from_value::<T>(to_value(&value).unwrap()).unwrap(),
        value
    );
}

#[test]
fn normalized_fixtures_preserve_identity_and_source_metadata() {
    let m = fixture(MODRINTH);
    let c = fixture(CURSEFORGE);
    assert_eq!(m.project.title, c.project.title);
    assert_ne!(m.project.id, c.project.id);
    assert_eq!(m.project.id.0.source(), Source::Modrinth);
    assert_eq!(c.project.id.0.source(), Source::Curseforge);
    assert_eq!(m.version.project, m.project.id);
    assert_eq!(c.version.project, c.project.id);
    assert_eq!(m.file.id.version, m.version.id);
    assert_eq!(c.file.id.version, c.version.id);
    assert_eq!(m.dependency.target_project, None);
    assert!(m.dependency.target_version.is_some());
    assert!(c.dependency.target_project.is_some());
    assert_eq!(c.dependency.target_version, None);
    assert_eq!(m.project.loaders, Some(vec![]));
    assert_eq!(c.project.loaders, None);
    assert_eq!(c.file.download, DownloadAccess::Blocked);
    assert_eq!(
        c.file.provenance.source_metadata["allowModDistribution"],
        false
    );
    assert_eq!(c.category.provenance.source_metadata["classId"], 6);
    assert_eq!(m.file.id.external_file.as_str(), "example.jar");
    for data in [m, c] {
        round_trip(data.project);
        round_trip(data.version);
        round_trip(data.file);
        round_trip(data.category);
        round_trip(data.dependency);
    }
}

#[test]
fn identifier_and_pagination_boundaries() {
    for malformed in [
        json!({"source":"curseforge","id":0}),
        json!({"source":"curseforge","id":-1}),
        json!({"source":"curseforge","id":"42"}),
        json!({"source":"modrinth","id":" "}),
        json!({"source":"modrinth","id":"\nkey"}),
        json!({"source":"local","id":""}),
    ] {
        assert!(serde_json::from_value::<ProjectId>(malformed).is_err());
    }
    let parse =
        |id| serde_json::from_value::<ProjectId>(json!({"source":"modrinth","id":id})).unwrap();
    assert_ne!(parse("aB"), parse("Ab"));
    assert!(
        serde_json::from_value::<PageRequest>(json!({"kind":"offset","offset":0,"limit":0}))
            .is_err()
    );
    let pagination = Pagination::Offset {
        max_offset: Some(999),
        max_limit: 100.try_into().unwrap(),
    };
    for (offset, limit, expected) in [
        (999, 100, Ok(())),
        (1000, 100, Err(SourceError::InvalidRequest)),
        (0, 101, Err(SourceError::InvalidRequest)),
    ] {
        assert_eq!(
            PageRequest::Offset {
                offset,
                limit: limit.try_into().unwrap()
            }
            .validate(pagination, Operation::Search),
            expected
        );
    }
    assert_eq!(
        PageRequest::Unpaged.validate(pagination, Operation::Search),
        Err(SourceError::Unsupported(Operation::Search))
    );
    round_trip(Page::<Project> {
        items: vec![],
        total: None,
        continuation: Continuation::LimitReached,
    });
}

#[test]
fn search_filters_distinguish_unsupported_from_invalid() {
    let caps = Capabilities {
        operations: vec![Operation::Search],
        content_kinds: vec![ContentKind::Mod],
        search_filters: vec![Filter::CategoryAny],
        search_sorts: vec![Sort::Relevance],
        search_pagination: Pagination::Unpaged,
        version_pagination: Pagination::Unpaged,
        dependent_pagination: Pagination::Unpaged,
        distribution: Distribution::PerFile,
    };
    round_trip(caps.clone());
    let category = fixture(CURSEFORGE).category.id;
    let mut request = SearchRequest {
        query: None,
        kind: None,
        categories: Some(CategoryFilter::Any(vec![category.clone()])),
        game_version: None,
        loader: None,
        license: None,
        environment: None,
        release_channel: None,
        sort: Sort::Relevance,
        locale: None,
        page: PageRequest::Unpaged,
    };
    assert_eq!(request.validate(Source::Curseforge, &caps), Ok(()));
    assert_eq!(
        request.validate(Source::Modrinth, &caps),
        Err(SourceError::InvalidRequest)
    );
    request.categories = Some(CategoryFilter::All(vec![category]));
    assert_eq!(
        request.validate(Source::Curseforge, &caps),
        Err(SourceError::Unsupported(Operation::Search))
    );
    round_trip(request);
}

#[test]
fn source_errors_map_to_safe_app_errors() {
    for (error, code, retryable) in [
        (SourceError::InvalidRequest, "INVALID_REQUEST", false),
        (SourceError::Disabled, "PROVIDER_DISABLED", false),
        (SourceError::Unauthorized, "PROVIDER_ACCESS_DENIED", false),
        (SourceError::Forbidden, "PROVIDER_ACCESS_DENIED", false),
        (SourceError::NotFound, "PROVIDER_NOT_FOUND", false),
        (
            SourceError::RateLimited {
                retry_after: Some(Duration::from_secs(42)),
            },
            "PROVIDER_RATE_LIMITED",
            false,
        ),
        (SourceError::Timeout, "PROVIDER_UNAVAILABLE", true),
        (SourceError::Unavailable, "PROVIDER_UNAVAILABLE", true),
        (
            SourceError::InvalidResponse,
            "PROVIDER_INVALID_RESPONSE",
            false,
        ),
        (
            SourceError::Unsupported(Operation::ResolveHash),
            "PROVIDER_UNSUPPORTED",
            false,
        ),
        (SourceError::Cancelled, "PROVIDER_CANCELLED", false),
    ] {
        let value = to_value(AppError::from(error)).unwrap();
        assert_eq!(value["code"], code);
        assert_eq!(value["retryable"], retryable);
        assert_eq!(value["params"], json!({}));
        assert!(
            value["correlation_id"]
                .as_str()
                .unwrap()
                .starts_with("ipc-")
        );
    }
}

struct FixtureProvider {
    source: Source,
    remaining: Result<Vec<Project>, SourceError>,
    caps: Capabilities,
}

macro_rules! unsupported {
    ($name:ident($($arg:ident: $arg_type:ty),*) -> $output:ty, $operation:ident) => {
        fn $name(&self, $($arg: $arg_type,)* _: CancellationToken) -> ProviderFuture<'_, $output> {
            Box::pin(async { Err(SourceError::Unsupported(Operation::$operation)) })
        }
    };
}

impl ContentProvider for FixtureProvider {
    fn source(&self) -> Source {
        self.source
    }
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn search(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async move {
            with_cancellation(&cancel, async {
                request.validate(self.source(), self.capabilities())?;
                let items = self.remaining.clone()?;
                Ok(Page {
                    total: Some(items.len() as u64),
                    items,
                    continuation: Continuation::End,
                })
            })
            .await
        })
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

#[test]
fn async_contract_isolates_sources_and_distinguishes_empty_unsupported_and_errors() {
    tauri::async_runtime::block_on(async {
        let caps = Capabilities {
            operations: vec![Operation::Search],
            content_kinds: vec![ContentKind::Mod],
            search_filters: vec![],
            search_sorts: vec![Sort::Relevance],
            search_pagination: Pagination::Unpaged,
            version_pagination: Pagination::Unpaged,
            dependent_pagination: Pagination::Unpaged,
            distribution: Distribution::PerFile,
        };
        let healthy: Box<dyn ContentProvider> = Box::new(FixtureProvider {
            source: Source::Modrinth,
            remaining: Ok(vec![fixture(MODRINTH).project]),
            caps: caps.clone(),
        });
        let request = SearchRequest {
            query: None,
            kind: None,
            categories: None,
            game_version: None,
            loader: None,
            license: None,
            environment: None,
            release_channel: None,
            sort: Sort::Relevance,
            locale: None,
            page: PageRequest::Unpaged,
        };
        let parent = CancellationToken::new();
        for error in [
            SourceError::Timeout,
            SourceError::RateLimited { retry_after: None },
            SourceError::Forbidden,
            SourceError::Disabled,
        ] {
            let failed = FixtureProvider {
                source: Source::Curseforge,
                remaining: Err(error.clone()),
                caps: caps.clone(),
            };
            assert_eq!(
                failed
                    .search(request.clone(), parent.child_token())
                    .await
                    .unwrap_err(),
                error
            );
            assert_eq!(
                healthy
                    .search(request.clone(), parent.child_token())
                    .await
                    .unwrap()
                    .items
                    .len(),
                1
            );
        }
        let empty = FixtureProvider {
            source: Source::Curseforge,
            remaining: Ok(vec![]),
            caps,
        };
        assert!(
            empty
                .search(request.clone(), parent.child_token())
                .await
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            empty.categories(parent.child_token()).await.unwrap_err(),
            SourceError::Unsupported(Operation::Categories)
        );
        let child = parent.child_token();
        parent.cancel();
        assert_eq!(
            healthy.search(request, child).await.unwrap_err(),
            SourceError::Cancelled
        );
    });
}

#[test]
fn in_flight_cancellation_drops_the_operation() {
    tauri::async_runtime::block_on(async {
        let token = CancellationToken::new();
        let child = token.child_token();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (guard, released) = tokio::sync::oneshot::channel::<()>();
        let worker = tokio::spawn(async move {
            with_cancellation(&child, async move {
                let _resource = guard;
                started.send(()).unwrap();
                std::future::pending::<Result<(), SourceError>>().await
            })
            .await
        });
        ready.await.unwrap();
        token.cancel();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), worker)
                .await
                .unwrap()
                .unwrap(),
            Err(SourceError::Cancelled)
        );
        assert!(released.await.is_err());
    });
}
