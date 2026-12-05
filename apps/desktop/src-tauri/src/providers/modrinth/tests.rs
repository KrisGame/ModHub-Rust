use std::sync::{Arc, Mutex};

use super::*;
use crate::providers::http_fixture::{Reply, reply};
use serde_json::{Value, json};

const VERSION: &str =
    include_str!("../../../../../../tests/fixtures/providers/modrinth-http-version.json");
const PROJECT: &str = r#"{"id":"Proj0001","title":"Fixture","project_type":"future-kind","categories":["technology"],"additional_categories":["utility"],"license":{"id":"MIT","name":"MIT License"},"status":"approved","token":"discard-this-field"}"#;
const SEARCH: &str = r#"{"offset":2,"limit":5,"total_hits":9,"hits":[{"project_id":"Proj0001","title":"Fixture","versions":["1.21.1"],"categories":["fabric"],"license":"MIT"}]}"#;

#[test]
fn category_facets_keep_boolean_groups_and_combine_with_license_and_environment() {
    let ids = vec![
        CategoryId(source("technology")),
        CategoryId(source("utility")),
    ];
    let mut request = SearchRequest {
        query: None,
        kind: Some(ContentKind::Mod),
        categories: Some(CategoryFilter::Any(ids.clone())),
        game_version: Some(GameVersion("1.21.1".to_owned().try_into().unwrap())),
        loader: Some(Loader::Fabric),
        license: Some("mit".to_owned().try_into().unwrap()),
        environment: Some(Environment::Client),
        release_channel: None,
        sort: Sort::Popularity,
        locale: None,
        page: PageRequest::Offset {
            offset: 0,
            limit: 12.try_into().unwrap(),
        },
    };
    let any: Vec<Vec<String>> = serde_json::from_str(&facets(&request).unwrap()).unwrap();
    request.categories = Some(CategoryFilter::All(ids));
    let all: Vec<Vec<String>> = serde_json::from_str(&facets(&request).unwrap()).unwrap();
    assert_eq!(
        any.last().unwrap(),
        &["categories:technology", "categories:utility"]
    );
    assert_eq!(all[all.len() - 2], ["categories:technology"]);
    assert_eq!(all.last().unwrap(), &["categories:utility"]);
    assert_eq!(&all[..5], &any[..5]);
    assert!(all[4].contains(&"environment:client_and_server".into()));
    assert!(!all[4].contains(&"environment:server_only".into()));

    let candidates: &[&[&str]] = &[
        &["categories:technology", "categories:utility"],
        &["categories:technology"],
        &["categories:utility"],
        &["categories:adventure"],
    ];
    let selected = |groups: &[Vec<String>]| {
        candidates
            .iter()
            .enumerate()
            .filter_map(|(index, categories)| {
                groups
                    .iter()
                    .all(|group| {
                        group
                            .iter()
                            .any(|facet| categories.contains(&facet.as_str()))
                    })
                    .then_some(index)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(selected(&all[5..]), [0]);
    assert_eq!(selected(&any[5..]), [0, 1, 2]);
}

fn server(replies: Vec<Reply>, timeout: Duration) -> (ModrinthProvider, Arc<Mutex<Vec<String>>>) {
    let (base, traffic) = crate::providers::http_fixture::server(replies, "v2");
    (ModrinthProvider::with_base(base, timeout).unwrap(), traffic)
}

fn source(id: &str) -> SourceId {
    SourceId::Modrinth(id.to_owned().try_into().unwrap())
}

fn project_id() -> ProjectId {
    ProjectId(source("Proj0001"))
}

fn version_id() -> VersionId {
    VersionId(source("Vers0001"))
}

fn run(test: impl Future<Output = ()>) {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(8), test)
            .await
            .unwrap();
    });
}

#[test]
fn search_encodes_documented_filters_and_pagination() {
    run(async {
        let (adapter, traffic) = server(vec![reply(200, "", SEARCH)], Duration::from_secs(1));
        let page = adapter
            .search(
                SearchRequest {
                    query: Some("snow & rain".into()),
                    kind: Some(ContentKind::Mod),
                    categories: Some(CategoryFilter::Any(vec![
                        CategoryId(source("technology")),
                        CategoryId(source("worldgen")),
                    ])),
                    game_version: Some(GameVersion("1.21.1".to_owned().try_into().unwrap())),
                    loader: Some(Loader::Fabric),
                    license: None,
                    environment: None,
                    release_channel: None,
                    sort: Sort::RecentlyUpdated,
                    locale: None,
                    page: PageRequest::Offset {
                        offset: 2,
                        limit: 5.try_into().unwrap(),
                    },
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(page.items[0].id, project_id());
        assert_eq!(page.items[0].loaders, None);
        assert_eq!(page.total, Some(9));
        assert_eq!(
            page.continuation,
            Continuation::Next {
                page: PageRequest::Offset {
                    offset: 3,
                    limit: 5.try_into().unwrap()
                }
            }
        );
        let traffic = traffic.lock().unwrap();
        let target = traffic[0].split_whitespace().nth(1).unwrap();
        let url = Url::parse(&format!("http://localhost{target}")).unwrap();
        assert_eq!(url.path(), "/v2/search");
        let query = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(query["query"], "snow & rain");
        assert_eq!(query["index"], "updated");
        assert_eq!(
            serde_json::from_str::<Value>(&query["facets"]).unwrap(),
            json!([
                ["all_project_types:mod"],
                ["versions:1.21.1"],
                ["categories:fabric"],
                ["categories:technology", "categories:worldgen"]
            ])
        );
        assert!(traffic[0].contains("KrisGame/ModHub-Rust/"));
    });
}

#[test]
fn project_versions_files_categories_and_dependencies_preserve_metadata() {
    run(async {
        let (adapter, traffic) = server(
            vec![
                reply(200, "", PROJECT),
                reply(200, "", format!("[{VERSION}]")),
                reply(200, "", VERSION),
                reply(200, "", VERSION),
                reply(
                    200,
                    "",
                    r#"[{"name":"technology","header":"categories","project_type":"mod","icon":"<svg/>"}]"#,
                ),
                reply(200, "", VERSION),
                reply(200, "", VERSION.replace("listed", "draft")),
            ],
            Duration::from_secs(1),
        );
        let cancel = CancellationToken::new();
        let project = adapter.project(project_id(), cancel.clone()).await.unwrap();
        assert_eq!(
            project.kinds,
            Some(vec![ContentKind::Other("future-kind".into())])
        );
        assert_eq!(project.categories.unwrap().len(), 2);
        assert_eq!(
            project.provenance.source_metadata["license"]["name"],
            "MIT License"
        );
        assert!(!project.provenance.source_metadata.contains_key("token"));
        let versions = adapter
            .versions(project_id(), PageRequest::Unpaged, cancel.clone())
            .await
            .unwrap();
        let version = &versions.items[0];
        assert_eq!(version.published_at_unix_ms, Some(1_735_689_600_000));
        assert_eq!(
            version.loaders,
            Some(vec![Loader::Fabric, Loader::Other("future-loader".into())])
        );
        let files = adapter.files(version_id(), cancel.clone()).await.unwrap();
        assert_eq!(files[0].primary, None);
        assert_eq!(files[0].hashes.as_ref().unwrap().len(), 2);
        assert_eq!(
            files[0].provenance.source_metadata["file_type"],
            "sources-jar"
        );
        assert_eq!(files[1].download, DownloadAccess::Unknown);
        assert_eq!(files[2].download, DownloadAccess::Unknown);
        let dependencies = adapter
            .dependencies(version_id(), cancel.clone())
            .await
            .unwrap();
        assert_eq!(dependencies[0].target_project, None);
        assert!(dependencies.iter().all(|edge| edge.origin_file.is_none()));
        assert!(dependencies[0].target_version.is_some());
        assert_eq!(
            dependencies[2].kind,
            DependencyKind::Other("future-relation".into())
        );
        assert_eq!(
            adapter.categories(cancel.clone()).await.unwrap()[0]
                .provenance
                .source_metadata["header"],
            "categories"
        );
        let matches = adapter
            .resolve_hash(
                FileHash {
                    algorithm: HashAlgorithm::Sha1,
                    digest: "0123456789abcdef0123456789abcdef01234567"
                        .to_owned()
                        .try_into()
                        .unwrap(),
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(
            adapter
                .download_metadata(matches[0].id.clone(), cancel)
                .await
                .unwrap()
                .download,
            DownloadAccess::Blocked
        );
        assert!(traffic.lock().unwrap()[5].starts_with(
            "GET /v2/version_file/0123456789abcdef0123456789abcdef01234567?algorithm=sha1 "
        ));
    });
}

#[test]
fn http_errors_redirect_and_invalid_json_remain_typed() {
    run(async {
        let (adapter, traffic) = server(
            vec![
                reply(403, "", ""),
                reply(404, "", ""),
                reply(302, "Location: http://127.0.0.1:1/\r\n", ""),
                reply(200, "", "{"),
                reply(200, "", PROJECT.replace("Proj0001", "Proj0002")),
            ],
            Duration::from_secs(1),
        );
        for expected in [
            SourceError::Forbidden,
            SourceError::NotFound,
            SourceError::InvalidResponse,
            SourceError::InvalidResponse,
            SourceError::InvalidResponse,
        ] {
            assert_eq!(
                adapter
                    .project(project_id(), CancellationToken::new())
                    .await
                    .unwrap_err(),
                expected
            );
        }
        assert_eq!(traffic.lock().unwrap().len(), 5);
    });
}

#[test]
fn rate_limits_are_shared_and_retries_are_bounded() {
    run(async {
        let (adapter, traffic) = server(
            vec![
                reply(429, "Retry-After: 1\r\n", ""),
                reply(
                    200,
                    "X-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: 20\r\n",
                    PROJECT,
                ),
            ],
            Duration::from_secs(3),
        );
        adapter
            .project(project_id(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            matches!(adapter.categories(CancellationToken::new()).await, Err(SourceError::RateLimited { retry_after: Some(delay) }) if delay > Duration::from_secs(2))
        );
        assert_eq!(traffic.lock().unwrap().len(), 2);
        let (adapter, traffic) = server(
            (0..3).map(|_| reply(503, "", "")).collect(),
            Duration::from_secs(1),
        );
        assert_eq!(
            adapter
                .project(project_id(), CancellationToken::new())
                .await
                .unwrap_err(),
            SourceError::Unavailable
        );
        assert_eq!(
            adapter
                .project(project_id(), CancellationToken::new())
                .await
                .unwrap_err(),
            SourceError::Unavailable
        );
        assert!((2..=3).contains(&traffic.lock().unwrap().len()));
    });
}

#[test]
fn timeout_and_in_flight_cancellation_release_the_request_slot() {
    run(async {
        let mut stalled = reply(200, "", PROJECT);
        stalled.3 = Duration::from_secs(2);
        let (adapter, traffic) = server(
            vec![
                stalled.clone(),
                reply(200, "", PROJECT),
                stalled,
                reply(200, "", PROJECT),
            ],
            Duration::from_millis(750),
        );
        adapter
            .project(project_id(), CancellationToken::new())
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        let observed = traffic.clone();
        tokio::spawn(async move {
            while observed.lock().unwrap().len() < 3 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            signal.cancel();
        });
        assert_eq!(
            adapter.project(project_id(), cancel).await.unwrap_err(),
            SourceError::Cancelled
        );
        adapter
            .project(project_id(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(traffic.lock().unwrap().len(), 4);
    });
}
