use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;
use crate::providers::http_fixture::{Reply, reply, server};

const FILE: &str =
    include_str!("../../../../../../tests/fixtures/providers/curseforge-http-file.json");
const KEY: &str = "fixture-header-value";
const PROJECT: &str = r#"{"id":100,"gameId":432,"name":"Fixture","slug":"fixture","classId":6,"allowModDistribution":true,"isAvailable":true,"links":{"websiteUrl":"https://www.curseforge.com/minecraft/mc-mods/fixture"},"x-api-key":"ignored"}"#;
const CLASSES: &str = r#"{"data":[{"id":6,"name":"Mods","slug":"mc-mods","isClass":true},{"id":4471,"name":"Modpacks","slug":"modpacks","isClass":true},{"id":12,"name":"Resource Packs","slug":"texture-packs","isClass":true},{"id":6552,"name":"Shaders","slug":"shaders","isClass":true},{"id":6945,"name":"Data Packs","slug":"data-packs","isClass":true},{"id":99,"name":"Decoration","classId":6,"parentCategoryId":6}]}"#;

fn provider(
    replies: Vec<Reply>,
    timeout: Duration,
) -> (CurseForgeProvider, Arc<Mutex<Vec<String>>>) {
    let (base, traffic) = server(replies, "v1");
    (
        CurseForgeProvider::with_key(base, timeout, KEY).unwrap(),
        traffic,
    )
}

fn get(data: &str) -> Reply {
    reply(200, "", format!(r#"{{"data":{data}}}"#))
}
fn id(value: u32) -> SourceId {
    SourceId::Curseforge(value.try_into().unwrap())
}
fn page(index: u32, limit: u32) -> PageRequest {
    PageRequest::Offset {
        offset: index,
        limit: limit.try_into().unwrap(),
    }
}
fn paged(raw: &str, index: u32, count: u32, total: u64) -> Reply {
    reply(
        200,
        "",
        format!(
            r#"{{"data":{raw},"pagination":{{"index":{index},"pageSize":5,"resultCount":{count},"totalCount":{total}}}}}"#
        ),
    )
}
fn run(test: impl Future<Output = ()>) {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(12), test)
            .await
            .unwrap()
    });
}

#[test]
fn fingerprint_lookup_uses_the_minecraft_endpoint_and_checks_exact_results() {
    run(async {
        let fingerprint = |value| FileHash {
            algorithm: HashAlgorithm::Other(FINGERPRINT_ALGORITHM.to_owned()),
            digest: dto::key(format!("{value}")).unwrap(),
        };
        let mut file: Value = serde_json::from_str(FILE).unwrap();
        if file.get("data").is_some() {
            file = file["data"].take();
        }
        file["fileFingerprint"] = json!(1234);
        let matched = json!({ "exactMatches": [{"file": file}], "exactFingerprints": [1234] });
        let (adapter, requests) = provider(
            vec![
                get(&matched.to_string()),
                get(PROJECT),
                get(&json!({"exactMatches": [], "unmatchedFingerprints": [999]}).to_string()),
            ],
            Duration::from_secs(2),
        );
        let files = adapter
            .resolve_hash(fingerprint(1234), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].provenance.source_metadata["project_id"],
            json!(100)
        );
        assert!(
            adapter
                .resolve_hash(fingerprint(999), CancellationToken::new())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(requests.lock().unwrap()[0].starts_with("POST /v1/fingerprints/432 "));
    });
}

#[test]
fn search_filters_sorts_and_paginates() {
    run(async {
        let (adapter, traffic) = provider(
            vec![
                reply(200, "", CLASSES),
                paged(&format!("[{PROJECT}]"), 0, 1, 5),
                paged("[]", 5, 0, 5),
            ],
            Duration::from_secs(2),
        );
        let mut request = SearchRequest {
            query: Some("snow & rain".into()),
            kind: Some(ContentKind::Mod),
            categories: Some(CategoryFilter::Any(vec![CategoryId(id(99))])),
            game_version: Some(GameVersion(dto::key("1.21.1".into()).unwrap())),
            loader: Some(Loader::NeoForge),
            license: None,
            environment: None,
            release_channel: None,
            sort: Sort::Downloads,
            locale: None,
            page: page(0, 5),
        };
        let cancel = CancellationToken::new();
        let result = adapter
            .search(request.clone(), cancel.clone())
            .await
            .unwrap();
        assert_eq!(result.items[0].kinds, Some(vec![ContentKind::Mod]));
        assert_eq!(result.continuation, Continuation::Next { page: page(1, 5) });
        request.kind = None;
        request.page = page(5, 5);
        assert!(
            adapter
                .search(request.clone(), cancel.clone())
                .await
                .unwrap()
                .items
                .is_empty()
        );
        request.page = page(9999, 2);
        assert_eq!(
            adapter
                .search(request.clone(), cancel.clone())
                .await
                .unwrap_err(),
            SourceError::InvalidRequest
        );
        request.page = page(0, 5);
        request.categories = Some(CategoryFilter::Any(vec![
            CategoryId(id(99)),
            CategoryId(id(100)),
        ]));
        assert_eq!(
            adapter.search(request, cancel).await.unwrap_err(),
            SourceError::Unsupported(Operation::Search)
        );
        let traffic = traffic.lock().unwrap();
        let target = traffic[1].split_whitespace().nth(1).unwrap();
        let url = Url::parse(&format!("http://localhost{target}")).unwrap();
        assert_eq!(url.path(), "/v1/mods/search");
        let query = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        for (name, value) in [
            ("searchFilter", "snow & rain"),
            ("gameId", "432"),
            ("classId", "6"),
            ("categoryId", "99"),
            ("gameVersion", "1.21.1"),
            ("modLoaderType", "6"),
            ("sortField", "6"),
            ("sortOrder", "desc"),
            ("index", "0"),
            ("pageSize", "5"),
        ] {
            assert_eq!(query[name], value);
        }
        assert_eq!(traffic.len(), 3);
    });
}

#[test]
fn release_filter_matches_version_and_loader_on_the_same_file_and_keeps_raw_cursor() {
    run(async {
        let project = r#"{"id":123,"name":"Fixture","latestFilesIndexes":[{"gameVersion":"1.21.1","modLoader":4,"releaseType":1},{"gameVersion":"1.20.1","modLoader":4,"releaseType":2},{"gameVersion":"1.21.1","modLoader":1,"releaseType":2}]}"#;
        let (adapter, traffic) = provider(
            vec![paged(&format!("[{project}]"), 0, 1, 2)],
            Duration::from_secs(2),
        );
        let result = adapter
            .search(
                SearchRequest {
                    query: None,
                    kind: None,
                    categories: None,
                    game_version: Some(GameVersion(dto::key("1.21.1".into()).unwrap())),
                    loader: Some(Loader::Fabric),
                    license: None,
                    environment: None,
                    release_channel: Some(ReleaseChannel::Beta),
                    sort: Sort::Popularity,
                    locale: None,
                    page: page(0, 5),
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(result.items.is_empty());
        assert_eq!(result.total, None);
        assert_eq!(result.continuation, Continuation::Next { page: page(1, 5) });
        let traffic = traffic.lock().unwrap();
        assert_eq!(traffic.len(), 1);
        assert!(traffic[0].contains("sortField=2"));
    });
}

#[test]
fn project_files_versions_dependencies_and_game_taxonomy() {
    run(async {
        let (adapter, traffic) = provider(
            vec![
                get(PROJECT),
                reply(200, "", CLASSES),
                paged(&format!("[{FILE}]"), 0, 1, 1),
                get(&format!("[{FILE}]")),
                get(PROJECT),
                get(&format!("[{FILE}]")),
                reply(200, "", CLASSES),
                get(r#"[{"versionString":"1.21.1"}]"#),
                get(
                    r#"[{"name":"neoforge-21","gameVersion":"1.21.1","type":6},{"name":"future","gameVersion":"1.21.1","type":88}]"#,
                ),
            ],
            Duration::from_secs(2),
        );
        let cancel = CancellationToken::new();
        let project_id = ProjectId(id(100));
        let version_id = VersionId(id(880));
        let project = adapter
            .project(project_id.clone(), cancel.clone())
            .await
            .unwrap();
        assert_eq!(project.kinds, Some(vec![ContentKind::Mod]));
        assert_eq!(project.license, None);
        assert!(!project.provenance.source_metadata.contains_key("x-api-key"));
        let versions = adapter
            .versions(project_id, page(0, 5), cancel.clone())
            .await
            .unwrap();
        let version = &versions.items[0];
        assert_eq!(version.id, version_id);
        assert_eq!(version.version_number, None);
        assert_eq!(version.loaders, Some(vec![Loader::NeoForge]));
        assert_eq!(
            version.game_versions.as_ref().unwrap()[0].0.as_str(),
            "1.21.1"
        );
        assert_eq!(version.channel, Some(ReleaseChannel::Other("88".into())));
        let file = adapter
            .files(version_id.clone(), cancel.clone())
            .await
            .unwrap()
            .remove(0);
        assert!(matches!(file.download, DownloadAccess::Direct { .. }));
        assert_eq!(file.hashes.unwrap().len(), 3);
        let deps = adapter
            .dependencies(version_id, cancel.clone())
            .await
            .unwrap();
        assert_eq!(deps[0].origin_file.as_ref(), Some(&file.id));
        assert_eq!(deps[0].target_project, Some(ProjectId(id(101))));
        assert_eq!(deps[1].kind, DependencyKind::Other("44".into()));
        assert_eq!(deps[1].target_version, None);
        let cats = adapter.categories(cancel.clone()).await.unwrap();
        assert_eq!(
            cats.iter()
                .filter(|cat| cat.parent.is_none() && cat.kind.is_some())
                .count(),
            5
        );
        assert_eq!(cats[5].parent, Some(CategoryId(id(6))));
        let games = adapter.minecraft_versions(cancel.clone()).await.unwrap();
        let releases = adapter
            .minecraft_loaders(Some(games[0].clone()), cancel)
            .await
            .unwrap();
        assert_eq!(releases[0].loader, Some(Loader::NeoForge));
        assert_eq!(releases[1].loader, Some(Loader::Other("88".into())));
        let trace = traffic.lock().unwrap();
        assert!(trace[3].starts_with("POST /v1/mods/files "));
        assert!(trace[3].ends_with(r#"{"fileIds":[880]}"#));
        assert!(trace[8].contains("version=1.21.1"));
    });
}

#[test]
fn availability_fails_closed_and_keeps_reason() {
    for (field, value, reason) in [
        ("isAvailable", json!(false), "unavailable"),
        ("isAvailable", Value::Null, "unknown"),
        ("downloadUrl", Value::Null, "missing_url"),
        (
            "downloadUrl",
            json!("https://example.invalid/files/1/a.jar"),
            "untrusted_url",
        ),
    ] {
        let mut file: Value = serde_json::from_str(FILE).unwrap();
        file[field] = value;
        let file: dto::FileDto = serde_json::from_value(file).unwrap();
        let project: dto::ProjectDto = serde_json::from_str(PROJECT).unwrap();
        let file = file.normalize(&project).unwrap();
        assert!(!matches!(file.download, DownloadAccess::Direct { .. }));
        assert_eq!(file.provenance.source_metadata["download_reason"], reason);
    }
    let file: dto::FileDto = serde_json::from_str(FILE).unwrap();
    let project: dto::ProjectDto = serde_json::from_str(&PROJECT.replace(
        "allowModDistribution\":true",
        "allowModDistribution\":false",
    ))
    .unwrap();
    let file = file.normalize(&project).unwrap();
    assert!(matches!(file.download, DownloadAccess::Manual { .. }));
    assert_eq!(
        file.provenance.source_metadata["download_reason"],
        "distribution_restricted"
    );
    let mut missing: Value = serde_json::from_str(FILE).unwrap();
    missing["downloadUrl"] = Value::Null;
    for availability in [json!(true), Value::Null] {
        missing["isAvailable"] = availability;
        let file: dto::FileDto = serde_json::from_value(missing.clone()).unwrap();
        let project =
            serde_json::from_str(r#"{"id":100,"name":"Fixture","allowModDistribution":true}"#)
                .unwrap();
        assert_eq!(
            file.normalize(&project).unwrap().download,
            DownloadAccess::Blocked
        );
    }
}

#[test]
fn credentials_errors_and_cross_origin_redirect_are_safe() {
    run(async {
        let url = Url::parse(API).unwrap();
        assert!(matches!(
            CurseForgeProvider::with_key(url.clone(), Duration::from_secs(1), ""),
            Err(SourceError::Disabled)
        ));
        assert!(matches!(
            CurseForgeProvider::with_key(url, Duration::from_secs(1), "fixture\r\nvalue"),
            Err(SourceError::Unauthorized)
        ));
        let (target, diverted) = server(vec![get(PROJECT)], "outside");
        let redirect = Box::leak(format!("Location: {target}\r\n").into_boxed_str());
        let (adapter, traffic) = provider(
            vec![
                reply(401, "", KEY),
                reply(403, "", KEY),
                reply(404, "", ""),
                reply(302, redirect, ""),
                reply(200, "", "{"),
            ],
            Duration::from_secs(2),
        );
        for expected in [
            SourceError::Unauthorized,
            SourceError::Forbidden,
            SourceError::NotFound,
            SourceError::InvalidResponse,
            SourceError::InvalidResponse,
        ] {
            let error = adapter
                .project(ProjectId(id(100)), CancellationToken::new())
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(
                !serde_json::to_string(&AppError::from(error))
                    .unwrap()
                    .contains(KEY)
            );
        }
        assert!(diverted.lock().unwrap().is_empty());
        let requests = traffic.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert!(requests.iter().all(|request| {
            request
                .lines()
                .any(|line| line == format!("x-api-key: {KEY}"))
        }));
    });
}

#[test]
fn throttling_transient_errors_timeout_and_cancellation() {
    run(async {
        let (adapter, traffic) = provider(
            vec![reply(429, "Retry-After: 15\r\n", "")],
            Duration::from_secs(2),
        );
        for _ in 0..2 {
            assert!(
                matches!(adapter.categories(CancellationToken::new()).await, Err(SourceError::RateLimited { retry_after: Some(delay) }) if delay > Duration::from_secs(2))
            );
        }
        assert_eq!(traffic.lock().unwrap().len(), 1);
        let (adapter, traffic) = provider(
            (0..3).map(|_| reply(503, "", "")).collect(),
            Duration::from_secs(2),
        );
        assert_eq!(
            adapter
                .categories(CancellationToken::new())
                .await
                .unwrap_err(),
            SourceError::Unavailable
        );
        assert!((2..=3).contains(&traffic.lock().unwrap().len()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}/v1", listener.local_addr().unwrap())).unwrap();
        // Keep the listening socket alive and send no response. This isolates
        // client timeout from delayed fixture writes and socket closure.
        let adapter = CurseForgeProvider::with_key(base, Duration::from_millis(300), KEY).unwrap();
        assert_eq!(
            adapter
                .categories(CancellationToken::new())
                .await
                .unwrap_err(),
            SourceError::Timeout
        );
        drop(listener);
        let token = CancellationToken::new();
        token.cancel();
        assert_eq!(
            adapter.categories(token).await.unwrap_err(),
            SourceError::Cancelled
        );
    });
}

#[test]
fn full_description_and_changelog_use_distinct_scoped_endpoints() {
    run(async {
        let (adapter, traffic) = provider(
            vec![
                get(r#""<p>Full description</p>""#),
                get(r#""<ul><li>Fix</li></ul>""#),
            ],
            Duration::from_secs(2),
        );
        let project = ProjectId(id(100));
        let cancel = CancellationToken::new();
        assert_eq!(
            adapter
                .project_description(project.clone(), cancel.clone())
                .await
                .unwrap()
                .as_deref(),
            Some("<p>Full description</p>")
        );
        assert_eq!(
            adapter
                .file_changelog(project, VersionId(id(42)), cancel)
                .await
                .unwrap()
                .as_deref(),
            Some("<ul><li>Fix</li></ul>")
        );
        let traffic = traffic.lock().unwrap();
        assert!(traffic[0].starts_with("GET /v1/mods/100/description "));
        assert!(traffic[1].starts_with("GET /v1/mods/100/files/42/changelog "));
    });
}
#[test]
fn version_snapshots_share_policy_only_in_the_current_scope() {
    run(async {
        let second = FILE.replace("\"id\": 880", "\"id\": 881");
        let (adapter, traffic) = provider(
            vec![
                get(&format!("[{FILE}]")),
                get(PROJECT),
                get(&format!("[{second}]")),
                get(&format!("[{FILE}]")),
            ],
            Duration::from_secs(2),
        );
        let cancel = CancellationToken::new();
        let mut scope = VersionReadScope::default();
        for number in [880, 881] {
            let details = adapter
                .version_details(VersionId(id(number)), &mut scope, cancel.child_token())
                .await
                .unwrap();
            assert_eq!(details.version.id, VersionId(id(number)));
            assert_eq!(
                details.dependencies[0].origin_file.as_ref(),
                Some(&details.files[0].id)
            );
            assert!(matches!(
                details.files[0].download,
                DownloadAccess::Direct { .. }
            ));
        }
        assert_eq!(scope.policy_requests(), 1);
        let mut next = VersionReadScope::default();
        next.limit_policy_requests(0);
        assert!(matches!(
            adapter
                .version_details(VersionId(id(880)), &mut next, cancel)
                .await,
            Err(SourceError::LocalLimitExceeded),
        ));
        assert!(next.policy_budget_exhausted());
        assert_eq!(next.policy_requests(), 0);
        assert_eq!(traffic.lock().unwrap().len(), 4);
    });
}
