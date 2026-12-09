use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant as WallClock,
};

use super::*;
use crate::{matching::catalog::CatalogMatching, providers::*};

mod compatibility;
mod policy;
mod preview;
mod reconcile;

fn key(value: &str) -> ExternalKey {
    value.to_owned().try_into().unwrap()
}

fn project(value: &str) -> ProjectId {
    ProjectId(SourceId::Modrinth(key(value)))
}

fn version(value: &str) -> VersionId {
    VersionId(SourceId::Modrinth(key(value)))
}

fn jar(version: &VersionId, name: &str) -> File {
    File {
        id: FileId {
            version: version.clone(),
            external_file: key(name),
        },
        filename: name.into(),
        size_bytes: None,
        hashes: None,
        primary: Some(true),
        download: DownloadAccess::Direct {
            url: "https://example.invalid/mod.jar".into(),
        },
        provenance: Provenance::default(),
    }
}

fn root(project_id: &str, version_id: &str) -> Selection {
    Selection {
        project: project(project_id),
        version: version(version_id),
        file: None,
    }
}

fn dependency(origin: &str, target: &str, kind: DependencyKind) -> Dependency {
    Dependency {
        origin: version(origin),
        origin_file: None,
        kind,
        target_project: Some(project(target)),
        target_version: None,
        filename: None,
        constraint: None,
        provenance: Provenance {
            fetched_at_unix_ms: Some(5),
            ..Default::default()
        },
    }
}

fn required(origin: &str, target: &str) -> Dependency {
    dependency(origin, target, DependencyKind::Required)
}

fn details(
    project_id: &str,
    version_id: &str,
    order: u64,
    dependencies: Vec<Dependency>,
) -> VersionDetails {
    let id = version(version_id);
    VersionDetails {
        files: vec![jar(&id, "mod.jar")],
        version: Version {
            id,
            project: project(project_id),
            name: None,
            version_number: Some(order.to_string()),
            game_versions: Some(vec![GameVersion(key("1.20.1"))]),
            loaders: Some(vec![Loader::Fabric]),
            channel: Some(ReleaseChannel::Release),
            published_at_unix_ms: Some(order),
            provenance: Provenance::default(),
        },
        dependencies,
    }
}

struct Fixture {
    source: Source,
    capabilities: Capabilities,
    versions: BTreeMap<VersionId, VersionDetails>,
    listings: BTreeMap<ProjectId, Vec<VersionId>>,
    detail_reads: Mutex<BTreeMap<VersionId, usize>>,
    page_reads: Mutex<BTreeMap<ProjectId, usize>>,
    failure: Option<SourceError>,
    reverse: bool,
    delay: Duration,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
}

impl Fixture {
    fn new(versions: impl IntoIterator<Item = VersionDetails>) -> Self {
        let mut fixture = Self {
            source: Source::Modrinth,
            capabilities: Capabilities {
                operations: vec![Operation::Versions],
                content_kinds: vec![ContentKind::Mod],
                search_filters: Vec::new(),
                search_sorts: Vec::new(),
                search_pagination: Pagination::Unpaged,
                version_pagination: Pagination::Unpaged,
                dependent_pagination: Pagination::Unpaged,
                distribution: Distribution::PerFile,
            },
            versions: BTreeMap::new(),
            listings: BTreeMap::new(),
            detail_reads: Mutex::default(),
            page_reads: Mutex::default(),
            failure: None,
            reverse: false,
            delay: Duration::ZERO,
            in_flight: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        };
        for row in versions {
            fixture.insert(row);
        }
        fixture
    }

    fn insert(&mut self, row: VersionDetails) {
        self.listings
            .entry(row.version.project.clone())
            .or_default()
            .push(row.version.id.clone());
        self.versions.insert(row.version.id.clone(), row);
    }

    fn assert_no_repeated_reads(&self) {
        assert!(
            self.detail_reads
                .lock()
                .unwrap()
                .values()
                .all(|count| *count == 1)
        );
        assert!(
            self.page_reads
                .lock()
                .unwrap()
                .values()
                .all(|count| *count == 1)
        );
    }
}

fn unused<T>(operation: Operation) -> ProviderFuture<'static, T> {
    Box::pin(async move { Err(SourceError::Unsupported(operation)) })
}

impl ContentProvider for Fixture {
    fn source(&self) -> Source {
        self.source
    }
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            *self
                .page_reads
                .lock()
                .unwrap()
                .entry(id.clone())
                .or_default() += 1;
            if let Some(error) = &self.failure {
                return Err(error.clone());
            }
            let mut items: Vec<_> = self
                .listings
                .get(&id)
                .into_iter()
                .flatten()
                .map(|id| self.versions[id].version.clone())
                .collect();
            if self.reverse {
                items.reverse();
            }
            if let PageRequest::Offset { offset, limit } = page {
                let total = items.len();
                items = items
                    .into_iter()
                    .skip(offset as usize)
                    .take(limit.get() as usize)
                    .collect();
                let next = offset as usize + items.len();
                return Ok(Page {
                    items,
                    total: Some(total as u64),
                    continuation: if next < total {
                        Continuation::Next {
                            page: PageRequest::Offset {
                                offset: next as u32,
                                limit,
                            },
                        }
                    } else {
                        Continuation::End
                    },
                });
            }
            Ok(Page {
                items,
                continuation: Continuation::End,
                total: None,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        _: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            *self
                .detail_reads
                .lock()
                .unwrap()
                .entry(id.clone())
                .or_default() += 1;
            let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(active, Ordering::SeqCst);
            struct Active<'a>(&'a AtomicUsize);
            impl Drop for Active<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _slot = Active(&self.in_flight);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if let Some(error) = &self.failure {
                return Err(error.clone());
            }
            let details = self.versions.get(&id).ok_or(SourceError::NotFound)?;
            let mut dependencies = details.dependencies.clone();
            let mut files = details.files.clone();
            if self.reverse {
                dependencies.reverse();
                files.reverse();
            }
            Ok(VersionDetails {
                version: details.version.clone(),
                files,
                dependencies,
            })
        })
    }

    fn search(&self, _: SearchRequest, _: CancellationToken) -> ProviderFuture<'_, Page<Project>> {
        unused(Operation::Search)
    }
    fn project(&self, _: ProjectId, _: CancellationToken) -> ProviderFuture<'_, Project> {
        unused(Operation::Project)
    }
    fn files(&self, _: VersionId, _: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        unused(Operation::Files)
    }
    fn dependencies(
        &self,
        _: VersionId,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        unused(Operation::Dependencies)
    }
    fn categories(&self, _: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        unused(Operation::Categories)
    }
    fn resolve_hash(&self, _: FileHash, _: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        unused(Operation::ResolveHash)
    }
    fn dependents(
        &self,
        _: ProjectId,
        _: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        unused(Operation::Dependents)
    }
    fn download_metadata(&self, _: FileId, _: CancellationToken) -> ProviderFuture<'_, File> {
        unused(Operation::DownloadMetadata)
    }
}

fn request(roots: &[Selection]) -> ResolveRequest<'_> {
    ResolveRequest {
        revision: Uuid::nil(),
        roots,
        game_version: GameVersion(key("1.20.1")),
        loader: Loader::Fabric,
        memberships: &[],
        observations: &[],
    }
}

fn resolve(
    fixture: &Fixture,
    roots: &[Selection],
    observations: &[DependencyObservation],
    limits: ResolveLimits,
) -> Resolution {
    let resolver = Resolver::new([fixture as &dyn ContentProvider], limits).unwrap();
    tauri::async_runtime::block_on(resolver.resolve(
        ResolveRequest {
            observations,
            ..request(roots)
        },
        CancellationToken::new(),
    ))
    .unwrap()
}

fn standard(fixture: &Fixture) -> Resolution {
    resolve(fixture, &[root("a", "a1")], &[], ResolveLimits::default())
}

fn problems(result: &Resolution) -> Vec<Problem> {
    result
        .graph
        .issues
        .iter()
        .map(|issue| issue.problem.clone())
        .collect()
}

#[test]
fn direct_dependency_and_version_only_identity() {
    let mut edge = required("a1", "b");
    edge.target_project = None;
    edge.target_version = Some(version("b1"));
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![edge]),
        details("b", "b1", 1, vec![]),
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.stats.requests, 2);
    assert_eq!(result.graph.nodes[1].project, project("b"));
    assert_eq!(result.graph.edges[0].to, Some(1));
    assert_eq!(
        result.graph.edges[0].relationship.evidence[0].observed_at_unix_ms,
        Some(5)
    );
}

#[test]
fn chain_explains_transitive_path() {
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b")]),
        details("b", "b1", 1, vec![required("b1", "c")]),
        details("c", "c1", 1, vec![]),
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.stats.depth, 2);
    assert_eq!(result.graph.path_to(2), Some(vec![0, 1]));
    assert_eq!(result.graph.path_to(0), Some(vec![]));
}

fn diamond() -> Fixture {
    Fixture::new([
        details("a", "a1", 1, vec![required("a1", "c"), required("a1", "b")]),
        details("b", "b1", 1, vec![required("b1", "d")]),
        details("c", "c1", 1, vec![required("c1", "d")]),
        details("d", "d1", 1, vec![]),
    ])
}

#[test]
fn diamond_deduplicates_library_metadata_and_file() {
    let fixture = diamond();
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.stats.requests, 7);
    assert_eq!(result.graph.nodes.len(), 4);
    assert_eq!(result.graph.edges.len(), 4);
    assert_eq!(result.graph.edges[2].to, result.graph.edges[3].to);
    fixture.assert_no_repeated_reads();
}

#[test]
fn cycles_close_and_self_reference_is_explicit() {
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "a"), required("a1", "b")]),
        details("b", "b1", 1, vec![required("b1", "a")]),
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.graph.cycles, [0, 2]);
    assert_eq!(
        result.graph.edges[0].from,
        result.graph.edges[0].to.unwrap()
    );
    assert_eq!(result.graph.edges[2].to, Some(0));
    fixture.assert_no_repeated_reads();
}

#[test]
fn conflicting_exact_constraints_preserve_both_artifacts_and_paths() {
    let mut older = required("b1", "d");
    older.constraint = Some("=1".into());
    let mut newer = required("c1", "d");
    newer.constraint = Some("=2".into());
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b"), required("a1", "c")]),
        details("b", "b1", 1, vec![older]),
        details("c", "c1", 1, vec![newer]),
        details("d", "d1", 1, vec![]),
        details("d", "d2", 2, vec![]),
    ]);
    let result = standard(&fixture);
    assert!(!result.graph.is_complete());
    assert_eq!(
        problems(&result),
        [Problem::VersionConflict {
            nodes: vec![3, 4],
            edges: vec![2, 3]
        }]
    );
    assert_eq!(result.graph.path_to(3), Some(vec![0, 2]));
    assert_eq!(result.graph.path_to(4), Some(vec![1, 3]));
    assert_ne!(result.graph.nodes[3].file, result.graph.nodes[4].file);
    fixture.assert_no_repeated_reads();
}

#[test]
fn later_exact_constraint_replays_broad_selection_without_stale_dependencies() {
    let mut exact = required("b1", "d");
    exact.target_version = Some(version("d1"));
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b"), required("a1", "d")]),
        details("b", "b1", 1, vec![exact]),
        details("d", "d1", 1, vec![]),
        details("d", "d2", 2, vec![required("d2", "missing")]),
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete(), "{:?}", problems(&result));
    assert_eq!(result.stats.passes, 2);
    assert_eq!(result.graph.nodes.len(), 3);
    assert_eq!(result.graph.nodes[2].version, version("d1"));
    assert_eq!(result.graph.edges[1].to, result.graph.edges[2].to);
    fixture.assert_no_repeated_reads();
}

#[test]
fn incompatible_version_is_checked_against_selected_version() {
    for forbidden in ["b1", "b2"] {
        let mut edge = dependency("a1", "b", DependencyKind::Incompatible);
        edge.target_version = Some(version(forbidden));
        let fixture = Fixture::new([
            details("a", "a1", 1, vec![required("a1", "b"), edge]),
            details("b", "b1", 1, vec![]),
        ]);
        let result = standard(&fixture);
        assert!(
            result
                .graph
                .edges
                .iter()
                .any(|edge| edge.role == EdgeRole::Incompatible)
        );
        if forbidden == "b1" {
            assert_eq!(problems(&result), [Problem::Incompatible { target: 1 }]);
        } else {
            assert!(result.graph.is_complete());
        }
    }
}

#[test]
fn advisory_and_discovery_edges_do_not_pull_targets() {
    let fixture = Fixture::new([details(
        "a",
        "a1",
        1,
        vec![
            dependency("a1", "b", DependencyKind::Optional),
            dependency("a1", "c", DependencyKind::Embedded),
        ],
    )]);
    let catalog = super::super::discovery::DiscoveryCatalog::default();
    let observations = catalog.discover(
        &project("a"),
        "Requires [Fabric API](https://modrinth.com/mod/fabric-api).",
        Some(15),
    );
    assert!(!observations.is_empty());
    let result = resolve(
        &fixture,
        &[root("a", "a1")],
        &observations,
        ResolveLimits::default(),
    );
    assert!(result.graph.is_complete());
    assert_eq!(result.stats.requests, 1);
    assert_eq!(
        result
            .graph
            .edges
            .iter()
            .filter(|edge| edge.role == EdgeRole::Advisory)
            .count(),
        2
    );
    assert!(
        result
            .graph
            .edges
            .iter()
            .any(|edge| edge.role == EdgeRole::Inferred)
    );
    assert!(result.graph.edges.iter().all(|edge| edge.to.is_none()));
}

#[test]
fn missing_version_file_and_ambiguous_identity_remain_explainable() {
    let mut missing = required("a1", "b");
    missing.target_version = Some(version("b99"));
    let mut file = required("a1", "c");
    file.filename = Some("missing.jar".into());
    let mut uncertain = required("a1", "d");
    uncertain.target_version = Some(version("c1"));
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![file, uncertain, missing]),
        details("c", "c1", 1, vec![]),
    ]);
    let result = standard(&fixture);
    assert_eq!(
        problems(&result),
        [
            Problem::MissingVersion,
            Problem::MissingFile,
            Problem::AmbiguousIdentity
        ]
    );
    assert!(result.graph.edges.iter().all(|edge| edge.to.is_none()));
}

#[test]
fn selected_file_scope_and_context_control_the_observations() {
    let mut a = details("a", "a1", 1, vec![]);
    let sibling = jar(&version("a1"), "sibling.jar");
    a.files.push(sibling.clone());
    let mut sibling_dep = required("a1", "sibling-only");
    sibling_dep.origin_file = Some(sibling.id);
    a.dependencies.push(sibling_dep);
    let primary = a.files[0].id.clone();
    let mut applicable =
        DependencyObservation::from_provider(&project("a"), &version("a1"), required("a1", "b"))
            .unwrap();
    applicable.origin.artifact = Some(Artifact::File(primary.clone()));
    applicable.context.loaders = Some(vec![Loader::Fabric]);
    let mut ignored = applicable.clone();
    ignored.target.project = Some(project("wrong-loader"));
    ignored.context.loaders = Some(vec![Loader::Forge]);
    let fixture = Fixture::new([a, details("b", "b1", 1, vec![])]);
    let result = resolve(
        &fixture,
        &[Selection {
            file: Some(primary.clone()),
            ..root("a", "a1")
        }],
        &[ignored, applicable],
        ResolveLimits::default(),
    );
    assert!(result.graph.is_complete());
    assert_eq!(result.graph.edges.len(), 1);
    assert_eq!(
        result.graph.edges[0].relationship.origin.artifact,
        Some(Artifact::File(primary))
    );
}

#[test]
fn raw_range_and_unknown_game_or_loader_do_not_confirm_compatibility() {
    let mut raw = required("a1", "b");
    raw.constraint = Some("[1,2)".into());
    let mut unknown = details("c", "c1", 1, vec![]);
    unknown.version.loaders = None;
    let mut wrong_loader = details("d", "d1", 1, vec![]);
    wrong_loader.version.loaders = Some(vec![Loader::Forge]);
    let mut wrong_game = details("e", "e1", 1, vec![]);
    wrong_game.version.game_versions = Some(vec![GameVersion(key("1.21"))]);
    let fixture = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![
                raw,
                required("a1", "c"),
                required("a1", "d"),
                required("a1", "e"),
            ],
        ),
        unknown,
        wrong_loader,
        wrong_game,
    ]);
    let result = standard(&fixture);
    assert_eq!(
        problems(&result),
        [
            Problem::UnsupportedConstraint,
            Problem::UnknownCompatibility,
            Problem::LoaderMismatch,
            Problem::GameVersionMismatch
        ]
    );
    assert_eq!(
        result.graph.edges[0]
            .relationship
            .context
            .version_constraint
            .as_deref(),
        Some("[1,2)")
    );
}

#[test]
fn unavailable_source_keeps_available_branch() {
    let a = details("a", "a1", 1, vec![required("a1", "b")]);
    let mut other = DependencyObservation::from_provider(
        &a.version.project,
        &a.version.id,
        required("a1", "unused"),
    )
    .unwrap();
    other.target.project = Some(ProjectId(SourceId::Curseforge(5.try_into().unwrap())));
    other.evidence_source = EvidenceSource::UserConfirmation;
    let online = Fixture::new([a, details("b", "b1", 1, vec![])]);
    let mut offline = Fixture::new([]);
    offline.source = Source::Curseforge;
    offline.failure = Some(SourceError::Unavailable);
    let resolver = Resolver::new(
        [&online as &dyn ContentProvider, &offline],
        ResolveLimits::default(),
    )
    .unwrap();
    let result = tauri::async_runtime::block_on(resolver.resolve(
        ResolveRequest {
            observations: &[other],
            ..request(&[root("a", "a1")])
        },
        CancellationToken::new(),
    ))
    .unwrap();
    assert_eq!(result.graph.nodes.len(), 2);
    assert_eq!(
        problems(&result),
        [Problem::Provider(SourceError::Unavailable)]
    );
}

#[test]
fn only_confirmed_matching_membership_reuses_a_project_across_sources() {
    let m: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"modrinth","id":"b"}, "title":"Example","slug":"example","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"source_metadata":{"wiki_url":"https://curseforge.com/minecraft/mc-mods/example"}}
    })).unwrap();
    let c: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"curseforge","id":123}, "title":"Example","slug":"example","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"official_url":"https://www.curseforge.com/minecraft/mc-mods/example/","source_metadata":{"wikiUrl":"https://modrinth.com/mod/example"}}
    })).unwrap();
    let memberships = CatalogMatching::new(100).observe(&[m, c.clone()]);
    assert_eq!(memberships.len(), 1);
    let a = details("a", "a1", 1, vec![required("a1", "b")]);
    let mut other = DependencyObservation::from_provider(
        &a.version.project,
        &a.version.id,
        required("a1", "b"),
    )
    .unwrap();
    other.target.project = Some(c.id);
    other.evidence_source = EvidenceSource::UserConfirmation;
    let fixture = Fixture::new([a, details("b", "b1", 1, vec![])]);
    let resolver =
        Resolver::new([&fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
    for groups in [&[][..], memberships.as_slice()] {
        let result = tauri::async_runtime::block_on(resolver.resolve(
            ResolveRequest {
                observations: std::slice::from_ref(&other),
                memberships: groups,
                ..request(&[root("a", "a1")])
            },
            CancellationToken::new(),
        ))
        .unwrap();
        assert_eq!(result.graph.is_complete(), !groups.is_empty());
        assert_eq!(result.graph.nodes.len(), 2);
        assert_eq!(
            matches!(
                result.graph.nodes[1].identity,
                ProjectIdentity::Canonical(_)
            ),
            !groups.is_empty()
        );
    }
}

#[test]
fn cancellation_drops_pending_request_and_revision_is_returned_for_publication() {
    tauri::async_runtime::block_on(async {
        let mut fixture = diamond();
        fixture.delay = Duration::from_millis(100);
        let fixture = std::sync::Arc::new(fixture);
        let resolver = Resolver::new(
            [fixture.as_ref() as &dyn ContentProvider],
            ResolveLimits::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let watching = fixture.clone();
        tokio::spawn(async move {
            while watching.in_flight.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            trigger.cancel();
        });
        let roots = [root("a", "a1")];
        assert_eq!(
            resolver.resolve(request(&roots), cancel.clone()).await,
            Err(SourceError::Cancelled)
        );
        assert_eq!(fixture.in_flight.load(Ordering::SeqCst), 0);
        let revision = Uuid::new_v4();
        let fresh = resolver
            .resolve(
                ResolveRequest {
                    revision,
                    ..request(&roots)
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(fresh.revision, revision);
        assert!(fresh.graph.is_complete());
    });
}

#[test]
fn resolver_limits_concurrent_operations() {
    tauri::async_runtime::block_on(async {
        let mut fixture = Fixture::new([details("a", "a1", 1, vec![])]);
        fixture.delay = Duration::from_millis(30);
        let resolver =
            Resolver::new([&fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
        let roots = [root("a", "a1")];
        let calls = (0..5).map(|_| resolver.resolve(request(&roots), CancellationToken::new()));
        // Join borrowed futures on the runtime, without requiring the API inputs to be static.
        let mut calls: Vec<_> = calls.map(Box::pin).collect();
        std::future::poll_fn(|cx| {
            calls.retain_mut(|call| match std::future::Future::poll(call.as_mut(), cx) {
                std::task::Poll::Ready(result) => {
                    assert!(result.unwrap().graph.is_complete());
                    false
                }
                std::task::Poll::Pending => true,
            });
            if calls.is_empty() {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        assert_eq!(fixture.peak.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn resource_limits_report_partial_results() {
    let limits = ResolveLimits::default();
    for (limits, expected) in [
        (ResolveLimits { depth: 1, ..limits }, Limit::Depth),
        (ResolveLimits { nodes: 2, ..limits }, Limit::Nodes),
        (ResolveLimits { edges: 1, ..limits }, Limit::Edges),
        (
            ResolveLimits {
                requests: 2,
                ..limits
            },
            Limit::Requests,
        ),
        (
            ResolveLimits {
                time: Duration::ZERO,
                ..limits
            },
            Limit::Time,
        ),
    ] {
        let result = resolve(&diamond(), &[root("a", "a1")], &[], limits);
        assert!(problems(&result).contains(&Problem::Limit(expected)));
        assert!(!result.graph.is_complete());
        assert!(result.graph.nodes.len() <= limits.nodes);
        assert!(result.graph.edges.len() <= limits.edges);
        assert!(result.stats.requests <= limits.requests);
    }
}

#[test]
fn order_is_independent_of_roots_edges_files_and_page_items() {
    let mut first = diamond();
    first.insert(details("d", "d0", 0, vec![]));
    let roots = [root("b", "b1"), root("a", "a1")];
    let mut reversed = roots.clone();
    reversed.reverse();
    let result = resolve(&first, &roots, &[], ResolveLimits::default());
    first.reverse = true;
    assert_eq!(
        result,
        resolve(&first, &reversed, &[], ResolveLimits::default())
    );
}

#[test]
fn complete_pagination_precedes_version_choice() {
    let mut fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b")]),
        details("b", "b1", 1, vec![]),
        details("b", "b2", 2, vec![]),
    ]);
    fixture.capabilities.version_pagination = Pagination::Offset {
        max_offset: None,
        max_limit: 1.try_into().unwrap(),
    };
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.graph.nodes[1].version, version("b2"));
    assert_eq!(result.stats.version_pages, 2);
}

#[test]
#[ignore = "run separately in release mode for timing"]
fn measure_synthetic_dependency_graphs() {
    for size in [100, 500, 1000] {
        let fixture = Fixture::new((0..size).map(|index| {
            let id = format!("p{index}");
            let key = format!("v{index}");
            let children = [2 * index + 1, 2 * index + 2, 2 * index + 3]
                .into_iter()
                .filter(|child| *child < size)
                .map(|child| required(&key, &format!("p{child}")))
                .collect();
            details(&id, &key, 1, children)
        }));
        let roots = [root("p0", "v0")];
        let mut samples = Vec::new();
        let mut last = None;
        for _ in 0..11 {
            let start = WallClock::now();
            let result = resolve(&fixture, &roots, &[], ResolveLimits::default());
            samples.push(start.elapsed().as_micros());
            assert!(result.graph.is_complete());
            assert_eq!(result.graph.nodes.len(), size);
            assert_eq!(result.stats.requests, 2 * size - 1);
            last = Some(result);
        }
        let result = last.unwrap();
        samples[1..].sort_unstable();
        println!(
            "nodes={} edges={} depth={} requests={} (pages={},details={}) complete={} passes={} cold_us={} warm_p50_us={} warm_max_us={}",
            result.graph.nodes.len(),
            result.graph.edges.len(),
            result.stats.depth,
            result.stats.requests,
            result.stats.version_pages,
            result.stats.version_details,
            result.graph.is_complete(),
            result.stats.passes,
            samples[0],
            (samples[5] + samples[6]) / 2,
            samples[10]
        );
    }
}
#[test]
fn exact_file_can_narrow_a_version_only_edge_with_or_without_a_primary() {
    for primary in [Some(true), None] {
        let mut a_to_b = required("a1", "b");
        a_to_b.target_project = None;
        a_to_b.target_version = Some(version("b1"));
        let mut b = details("b", "b1", 1, vec![]);
        b.files[0].primary = primary;
        let mut alternative = jar(&version("b1"), "alternative.jar");
        alternative.primary = Some(false);
        let mut c_to_b = DependencyObservation::from_provider(
            &project("c"),
            &version("c1"),
            required("c1", "b"),
        )
        .unwrap();
        c_to_b.target.artifact = Some(Artifact::File(alternative.id.clone()));
        b.files.push(alternative.clone());
        let fixture = Fixture::new([
            details("a", "a1", 1, vec![a_to_b, required("a1", "c")]),
            b,
            details("c", "c1", 1, vec![]),
        ]);
        let result = resolve(
            &fixture,
            &[root("a", "a1")],
            &[c_to_b],
            ResolveLimits::default(),
        );
        assert!(result.graph.is_complete(), "{:?}", problems(&result));
        assert_eq!(result.stats.passes, 2);
        let bound: Vec<_> = result
            .graph
            .edges
            .iter()
            .filter(|edge| edge.relationship.target.artifact.is_some())
            .map(|edge| edge.to.unwrap())
            .collect();
        assert_eq!(bound.len(), 2);
        assert_eq!(bound[0], bound[1]);
        let bound = bound[0];
        assert_eq!(result.graph.nodes[bound].file, alternative.id);
        fixture.assert_no_repeated_reads();
    }
}

#[test]
fn broad_selection_skips_definitively_unavailable_files() {
    let mut newest = details("b", "b2", 2, vec![]);
    newest.files[0].download = DownloadAccess::Blocked;
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b")]),
        details("b", "b1", 1, vec![]),
        newest,
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.graph.nodes[1].version, version("b1"));
}

#[test]
fn invalid_authoritative_target_and_unknown_declaration_are_not_inference() {
    let mut missing = required("a1", "unused");
    missing.target_project = None;
    missing.filename = Some("unbound.jar".into());
    let fixture = Fixture::new([details(
        "a",
        "a1",
        1,
        vec![
            missing,
            dependency("a1", "b", DependencyKind::Other("new_type".into())),
        ],
    )]);
    let result = standard(&fixture);
    assert_eq!(
        problems(&result),
        [Problem::UnresolvedTarget, Problem::UnknownRelationKind]
    );
    assert!(
        result
            .graph
            .edges
            .iter()
            .all(|edge| edge.role == EdgeRole::Uncertain)
    );
}

#[test]
fn nonoverlapping_exact_required_and_optional_constraints_are_distinct() {
    let mut direct = required("a1", "b");
    direct.constraint = Some("=2".into());
    let mut optional = dependency("a1", "b", DependencyKind::Optional);
    optional.constraint = Some("=1".into());
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![optional, direct]),
        details("b", "b2", 2, vec![]),
    ]);
    let result = standard(&fixture);
    assert!(result.graph.is_complete());
    assert_eq!(result.graph.edges[0].role, EdgeRole::Required);
    assert_eq!(result.graph.edges[1].role, EdgeRole::Advisory);
    assert!(result.graph.edges[1].to.is_none());
}
