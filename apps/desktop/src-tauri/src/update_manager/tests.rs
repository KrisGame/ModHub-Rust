use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::{Shutdown, TcpListener},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use modhub::{
    dependencies::resolver::preview::{PinMode, PlanStatus},
    downloads::{RetryPolicy, UrlPolicy},
    error::ErrorCode,
    install::InstallTransactionState,
    jobs::JobManager,
    lockfile::{LockfileLoadOutcome, parse_lockfile_str},
    matching::catalog::CatalogMatching,
    profiles::{CreateProfileInput, ProfileId, ProfileLoader, ProfileState},
    providers::{
        Capabilities, Category, ContentKind, ContentProvider, Continuation, Dependency,
        DependencyKind, Distribution, DownloadAccess, ExternalKey, File, FileHash, FileId,
        GameVersion, HashAlgorithm, Loader, Operation, Page, PageRequest, Pagination, Project,
        ProjectId, Provenance, ProviderFuture, ReleaseChannel, SearchRequest, Source, SourceError,
        SourceId, Version, VersionDetails, VersionId, VersionReadScope,
    },
    updates::{
        MigrationDecision, MigrationEntryDecision, MigrationItemStatus, UpdateItemStatus,
        UpdateScope,
    },
};
use sha1::Sha1;
use sha2::{Digest, Sha512};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;
use crate::{
    app_paths::AppPaths,
    downloads_manager::{AppPathsDiskSpaceChecker, DownloadConfig, DownloadManager},
    install_engine::{
        DefaultRuntimeGameGuard, FaultInjector, FaultPoint, InstallConfig, InstallEngine,
    },
    preview::{
        PreviewPolicyInput, PreviewRequest, PreviewSelectionInput, execute_profile_preview_plan,
    },
    storage::Storage,
};

// ============================================================================
// Test Infrastructure: Local HTTP server & deterministic Mock ContentProvider
// ============================================================================

struct LocalHttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl LocalHttpServer {
    fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let routes = Arc::new(routes);
        thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let routes = Arc::clone(&routes);
                        thread::spawn(move || {
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut line = String::new();
                            let _ = reader.read_line(&mut line);
                            let path = line.split_whitespace().nth(1).unwrap_or("/");
                            loop {
                                let mut hdr = String::new();
                                if reader.read_line(&mut hdr).unwrap_or(0) == 0
                                    || hdr == "\r\n"
                                    || hdr == "\n"
                                {
                                    break;
                                }
                            }
                            if let Some(body) = routes.get(path) {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(body);
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            }
                            let _ = stream.flush();
                            let _ = stream.shutdown(Shutdown::Write);
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { port, stop }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct MockProvider {
    source: Option<Source>,
    projects: Mutex<BTreeMap<ProjectId, Project>>,
    versions: Mutex<BTreeMap<ProjectId, Vec<Version>>>,
    details: Mutex<BTreeMap<VersionId, VersionDetails>>,
    fail_projects: Mutex<Option<SourceError>>,
    versions_calls: AtomicUsize,
    details_calls: AtomicUsize,
}

impl MockProvider {
    fn new(source: Source) -> Arc<Self> {
        Arc::new(Self {
            source: Some(source),
            ..Default::default()
        })
    }

    fn set_project(&self, project: Project) {
        self.projects
            .lock()
            .unwrap()
            .insert(project.id.clone(), project);
    }

    fn add_version(
        &self,
        project: ProjectId,
        version: Version,
        files: Vec<File>,
        dependencies: Vec<Dependency>,
    ) {
        self.projects
            .lock()
            .unwrap()
            .entry(project.clone())
            .or_insert_with(|| Project {
                id: project.clone(),
                title: format!("{:?}", project.0),
                slug: None,
                summary: None,
                kinds: Some(vec![ContentKind::Mod]),
                categories: None,
                game_versions: version.game_versions.clone(),
                loaders: version.loaders.clone(),
                license: None,
                provenance: Provenance::default(),
            });
        self.versions
            .lock()
            .unwrap()
            .entry(project)
            .or_default()
            .push(version.clone());
        self.details.lock().unwrap().insert(
            version.id.clone(),
            VersionDetails {
                version,
                files,
                dependencies,
            },
        );
    }
}

impl ContentProvider for MockProvider {
    fn source(&self) -> Source {
        self.source.unwrap_or(Source::Modrinth)
    }

    fn capabilities(&self) -> &Capabilities {
        static CAPS: std::sync::OnceLock<Capabilities> = std::sync::OnceLock::new();
        CAPS.get_or_init(|| Capabilities {
            operations: vec![
                Operation::Search,
                Operation::Project,
                Operation::Versions,
                Operation::Files,
                Operation::Dependencies,
            ],
            content_kinds: vec![ContentKind::Mod, ContentKind::ResourcePack],
            search_filters: vec![],
            search_sorts: vec![],
            search_pagination: Pagination::Unpaged,
            version_pagination: Pagination::Unpaged,
            dependent_pagination: Pagination::Unpaged,
            distribution: Distribution::PerFile,
        })
    }

    fn search(
        &self,
        request: SearchRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async move {
            let items = self
                .projects
                .lock()
                .unwrap()
                .values()
                .filter(|project| {
                    request
                        .query
                        .as_ref()
                        .is_none_or(|q| project.title.contains(q))
                })
                .cloned()
                .collect();
            Ok(Page {
                items,
                total: None,
                continuation: Continuation::End,
            })
        })
    }

    fn project(&self, id: ProjectId, _cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async move {
            self.projects
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .ok_or(SourceError::NotFound)
        })
    }

    fn versions(
        &self,
        id: ProjectId,
        _page: PageRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        self.versions_calls.fetch_add(1, Ordering::AcqRel);
        Box::pin(async move {
            if let Some(err) = self.fail_projects.lock().unwrap().clone() {
                return Err(err);
            }
            let items = self
                .versions
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .unwrap_or_default();
            Ok(Page {
                items,
                total: None,
                continuation: Continuation::End,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        self.details_calls.fetch_add(1, Ordering::AcqRel);
        Box::pin(async move {
            if let Some(err) = self.fail_projects.lock().unwrap().clone() {
                return Err(err);
            }
            let d = self
                .details
                .lock()
                .unwrap()
                .get(&id)
                .map(|v| VersionDetails {
                    version: v.version.clone(),
                    files: v.files.clone(),
                    dependencies: v.dependencies.clone(),
                });
            d.ok_or(SourceError::NotFound)
        })
    }

    fn files(&self, _id: VersionId, _cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Files)) })
    }

    fn dependencies(
        &self,
        _id: VersionId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependencies)) })
    }

    fn categories(&self, _cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn resolve_hash(
        &self,
        _hash: FileHash,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn dependents(
        &self,
        _id: ProjectId,
        _page: PageRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependents)) })
    }

    fn download_metadata(
        &self,
        _id: FileId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, File> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::DownloadMetadata)) })
    }
}

struct TestFaultInjector(Mutex<Option<FaultPoint>>);

impl TestFaultInjector {
    fn new(point: Option<FaultPoint>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(point)))
    }
    fn set(&self, point: Option<FaultPoint>) {
        *self.0.lock().unwrap() = point;
    }
}

impl FaultInjector for TestFaultInjector {
    fn check(&self, point: FaultPoint) -> Result<(), AppError> {
        if *self.0.lock().unwrap() == Some(point) {
            return Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "injected_migration_fault",
            ));
        }
        Ok(())
    }
}

fn mr_project(slug: &str) -> ProjectId {
    ProjectId(SourceId::Modrinth(
        ExternalKey::try_from(slug.to_owned()).unwrap(),
    ))
}

fn mr_version(id: &str) -> VersionId {
    VersionId(SourceId::Modrinth(
        ExternalKey::try_from(id.to_owned()).unwrap(),
    ))
}

fn mr_file_id(ver_id: &str, file_id: &str) -> FileId {
    FileId {
        version: mr_version(ver_id),
        external_file: ExternalKey::try_from(file_id.to_owned()).unwrap(),
    }
}

fn cf_project(id: u32) -> ProjectId {
    ProjectId(SourceId::Curseforge(std::num::NonZeroU32::new(id).unwrap()))
}

fn cf_version(id: u32) -> VersionId {
    VersionId(SourceId::Curseforge(std::num::NonZeroU32::new(id).unwrap()))
}

fn cf_file_id(ver_id: u32, file_id: u32) -> FileId {
    FileId {
        version: cf_version(ver_id),
        external_file: ExternalKey::try_from(file_id.to_string()).unwrap(),
    }
}

fn make_jar_bytes(name: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zip = ZipWriter::new(cursor);
        let opts = SimpleFileOptions::default();
        zip.start_file("fabric.mod.json", opts).unwrap();
        let manifest = format!(r#"{{"schemaVersion":1,"id":"{name}","version":"1.0.0"}}"#);
        zip.write_all(manifest.as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    buf
}

fn file_hashes(bytes: &[u8]) -> Vec<FileHash> {
    vec![
        FileHash {
            algorithm: HashAlgorithm::Sha1,
            digest: ExternalKey::try_from(hex::encode(Sha1::digest(bytes))).unwrap(),
        },
        FileHash {
            algorithm: HashAlgorithm::Sha512,
            digest: ExternalKey::try_from(hex::encode(Sha512::digest(bytes))).unwrap(),
        },
    ]
}

fn make_version(
    proj: ProjectId,
    ver_id: VersionId,
    ver_num: Option<&str>,
    games: &[&str],
    loaders: &[Loader],
    channel: ReleaseChannel,
    published_at_unix_ms: Option<u64>,
) -> Version {
    Version {
        id: ver_id,
        project: proj,
        name: None,
        version_number: ver_num.map(str::to_owned),
        game_versions: Some(
            games
                .iter()
                .map(|g| GameVersion(ExternalKey::try_from((*g).to_owned()).unwrap()))
                .collect(),
        ),
        loaders: Some(loaders.to_vec()),
        channel: Some(channel),
        published_at_unix_ms,
        provenance: Provenance::default(),
    }
}

fn make_direct_file(id: FileId, filename: &str, bytes: &[u8], url: String) -> File {
    File {
        id,
        filename: filename.to_owned(),
        size_bytes: Some(bytes.len() as u64),
        hashes: Some(file_hashes(bytes)),
        primary: Some(true),
        download: DownloadAccess::Direct { url },
        provenance: Provenance::default(),
    }
}

struct TestHarness {
    _temp: tempfile::TempDir,
    storage: Storage,
    _downloads: DownloadManager,
    engine: InstallEngine,
    jobs: JobManager,
    updates: UpdateService,
    faults: Arc<TestFaultInjector>,
}

impl TestHarness {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(temp.path()).unwrap();
        let storage = Storage::open(&paths).await.unwrap();
        let jobs = JobManager::new();
        let dl_cfg = DownloadConfig {
            url_policy: UrlPolicy {
                allow_loopback_http: true,
                extra_allowed_hosts: vec!["127.0.0.1".into()],
                ..UrlPolicy::default()
            },
            retry_policy: RetryPolicy {
                max_retries: 0,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(5),
                max_retry_after: Duration::from_secs(1),
            },
            ..DownloadConfig::default()
        };
        let disk: Arc<dyn crate::downloads_manager::DiskSpaceChecker> =
            Arc::new(AppPathsDiskSpaceChecker);
        let downloads =
            DownloadManager::with_config(storage.clone(), jobs.clone(), dl_cfg, Arc::clone(&disk))
                .unwrap();
        let faults = TestFaultInjector::new(None);
        let faults_dyn: Arc<dyn FaultInjector> = faults.clone();
        let engine = InstallEngine::with_test_faults(
            storage.clone(),
            downloads.clone(),
            jobs.clone(),
            InstallConfig::default(),
            disk,
            Arc::new(DefaultRuntimeGameGuard),
            faults_dyn,
        )
        .unwrap();
        let updates = UpdateService::new();
        Self {
            _temp: temp,
            storage,
            _downloads: downloads,
            engine,
            jobs,
            updates,
            faults,
        }
    }

    async fn create_profile(&self, game: &str, loader: ProfileLoader) -> Uuid {
        let p = self
            .storage
            .profiles()
            .create(CreateProfileInput {
                name: "TestPack".to_owned(),
                description: String::new(),
                icon: None,
                game_version: game.to_owned(),
                loader,
                loader_version: None,
                java_selection: None,
                jvm_memory_mb: None,
                jvm_args: Vec::new(),
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap();
        p.id.as_uuid()
    }

    async fn install_initial(
        &self,
        profile_id: Uuid,
        game: &str,
        loader: Loader,
        roots: Vec<PreviewSelectionInput>,
        providers: &[Arc<dyn ContentProvider>],
    ) {
        let req = PreviewRequest {
            revision: Uuid::new_v4(),
            profile_id: Some(profile_id),
            game_version: game.to_owned(),
            loader,
            loader_version: None,
            java_version: None,
            side: Some(crate::preview::SideInput::Client),
            datapack_world: None,
            roots,
            policy: PreviewPolicyInput::default(),
            relationship_choices: Vec::new(),
            removals: Vec::new(),
            confirmations: Vec::new(),
        };
        let (plan, _, mut kinds, _) = execute_profile_preview_plan(
            req,
            providers,
            &[],
            Some(&self.storage),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_ne!(plan.status(), PlanStatus::Blocked);
        for action in plan.actions() {
            if let Some(target) = &action.target {
                kinds
                    .entry(target.project.clone())
                    .or_insert(ContentKind::Mod);
            }
        }
        let profile = self.storage.profiles().get(profile_id).await.unwrap();
        let res = self
            .engine
            .execute_plan(
                ExecuteInstallRequest {
                    profile_id,
                    plan,
                    context: InstallPlanContext {
                        project_kinds: kinds,
                        expected_profile_revision: Some(profile.revision),
                        ..Default::default()
                    },
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(res.state, InstallTransactionState::Completed);
    }
}

fn block_on<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Runtime::new().unwrap().block_on(fut);
}

#[test]
fn update_check_distinguishes_available_up_to_date_and_indeterminate_without_date_fallback() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let bytes_a1 = make_jar_bytes("moda1");
        let bytes_a10 = make_jar_bytes("moda10");
        let bytes_a2 = make_jar_bytes("moda2");
        let bytes_b1 = make_jar_bytes("modb1");
        let bytes_c1 = make_jar_bytes("modc1");
        let bytes_c_weird = make_jar_bytes("modcw");

        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/a1.jar".into(), bytes_a1.clone()),
            ("/a2.jar".into(), bytes_a2.clone()),
            ("/a10.jar".into(), bytes_a10.clone()),
            ("/b1.jar".into(), bytes_b1.clone()),
            ("/c1.jar".into(), bytes_c1.clone()),
            ("/cw.jar".into(), bytes_c_weird.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        // ModA: installed 1.2.0. Upstream has 1.10.0 (older timestamp!) and 1.3.0 (newer timestamp!).
        // Semantic compare_versions MUST choose 1.10.0 > 1.3.0 > 1.2.0 (never date or lexicographical)!
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a1"),
                Some("1.2.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("a1", "a1"),
                "moda-1.2.0.jar",
                &bytes_a1,
                srv.url("/a1.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a2"),
                Some("1.3.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(999),
            ),
            vec![make_direct_file(
                mr_file_id("a2", "a2"),
                "moda-1.3.0.jar",
                &bytes_a2,
                srv.url("/a2.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a10"),
                Some("1.10.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(50),
            ),
            vec![make_direct_file(
                mr_file_id("a10", "a10"),
                "moda-1.10.0.jar",
                &bytes_a10,
                srv.url("/a10.jar"),
            )],
            vec![],
        );

        // ModB: already on latest 2.0.0 (upstream 2.1.0 is for 1.21.4 only) -> UpToDate
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b1"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("b1", "b1"),
                "modb-2.0.0.jar",
                &bytes_b1,
                srv.url("/b1.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b2"),
                Some("2.1.0"),
                &["1.21.4"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("b2", "b2"),
                "modb-2.1.0.jar",
                &bytes_b1,
                srv.url("/b1.jar"),
            )],
            vec![],
        );

        // ModC: installed 1.0.0, upstream has "mc1.21-custom" (non-semver on Fabric, newer timestamp!) -> Indeterminate, NOT UpdateAvailable
        mr.add_version(
            mr_project("modc"),
            make_version(
                mr_project("modc"),
                mr_version("c1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("c1", "c1"),
                "modc-1.0.0.jar",
                &bytes_c1,
                srv.url("/c1.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("modc"),
            make_version(
                mr_project("modc"),
                mr_version("cw"),
                Some("mc1.21-custom"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(9999),
            ),
            vec![make_direct_file(
                mr_file_id("cw", "cw"),
                "modc-custom.jar",
                &bytes_c_weird,
                srv.url("/cw.jar"),
            )],
            vec![],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: mr_project("moda"),
                    version: mr_version("a1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("modb"),
                    version: mr_version("b1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("modc"),
                    version: mr_version("c1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        let report = h
            .updates
            .check_profile_updates(
                CheckUpdatesRequest {
                    profile_id: pid,
                    entry_keys: None,
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    java_version: None,
                    side: None,
                },
                providers,
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        assert_eq!(report.summary.available_count, 1);
        assert_eq!(report.summary.up_to_date_count, 1);
        assert_eq!(report.summary.indeterminate_count, 1);

        let a = report
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("moda")))
            .unwrap();
        assert_eq!(a.status, UpdateItemStatus::UpdateAvailable);
        assert_eq!(
            a.candidate.as_ref().unwrap().candidate_version.as_deref(),
            Some("1.10.0")
        );

        let b = report
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("modb")))
            .unwrap();
        assert_eq!(b.status, UpdateItemStatus::UpToDate);

        let c = report
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("modc")))
            .unwrap();
        assert_eq!(c.status, UpdateItemStatus::Indeterminate);
        assert!(!c.auto_selectable);
    });
}

#[test]
fn update_manager_protects_pinned_manual_and_locally_modified_files() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let b1 = make_jar_bytes("mod1");
        let b2 = make_jar_bytes("mod2");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/1.jar".into(), b1.clone()),
            ("/2.jar".into(), b2.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        for slug in ["pinned_mod", "modified_mod"] {
            mr.add_version(
                mr_project(slug),
                make_version(
                    mr_project(slug),
                    mr_version(&format!("{slug}_v1")),
                    Some("1.0.0"),
                    &["1.21.1"],
                    &[Loader::Fabric],
                    ReleaseChannel::Release,
                    Some(100),
                ),
                vec![make_direct_file(
                    mr_file_id(&format!("{slug}_v1"), "f1"),
                    &format!("{slug}-1.0.0.jar"),
                    &b1,
                    srv.url("/1.jar"),
                )],
                vec![],
            );
            mr.add_version(
                mr_project(slug),
                make_version(
                    mr_project(slug),
                    mr_version(&format!("{slug}_v2")),
                    Some("2.0.0"),
                    &["1.21.1"],
                    &[Loader::Fabric],
                    ReleaseChannel::Release,
                    Some(200),
                ),
                vec![make_direct_file(
                    mr_file_id(&format!("{slug}_v2"), "f2"),
                    &format!("{slug}-2.0.0.jar"),
                    &b2,
                    srv.url("/2.jar"),
                )],
                vec![],
            );
        }

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: mr_project("pinned_mod"),
                    version: mr_version("pinned_mod_v1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("modified_mod"),
                    version: mr_version("modified_mod_v1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        // Pin pinned_mod in lockfile and locally modify modified_mod on disk; also drop a manual untracked jar!
        let profile_id = ProfileId::from_uuid(pid).unwrap();
        let dirs = h.storage.paths().verify_profile_dir(profile_id).unwrap();
        let raw_lf = fs::read_to_string(dirs.root.join("lockfile.json")).unwrap();
        let LockfileLoadOutcome::Valid(mut lf) = parse_lockfile_str(&raw_lf, profile_id) else {
            panic!("valid lockfile");
        };
        for e in &mut lf.entries {
            if e.project == Some(mr_project("pinned_mod")) {
                e.pin = PinMode::Version;
            }
        }
        fs::write(
            dirs.root.join("lockfile.json"),
            serde_json::to_vec_pretty(&lf).unwrap(),
        )
        .unwrap();
        fs::write(
            dirs.game.join("mods/modified_mod-1.0.0.jar"),
            b"locally-edited",
        )
        .unwrap();
        fs::write(
            dirs.game.join("mods/user-custom.jar"),
            make_jar_bytes("custom"),
        )
        .unwrap();

        let preview = h
            .updates
            .plan_profile_updates(
                PlanUpdatesRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    scope: UpdateScope::AllEligible,
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    target_overrides: vec![],
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        // None of the protected/modified/untracked files are auto-selected for update!
        assert!(!preview.can_apply);
        assert_eq!(preview.check.summary.available_count, 0);
        assert_eq!(preview.check.summary.pinned_count, 1);
        let mod_entry = preview
            .check
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("modified_mod")))
            .unwrap();
        assert_eq!(mod_entry.status, UpdateItemStatus::LocallyModified);
        let custom_entry = preview
            .check
            .entries
            .iter()
            .find(|e| e.filename == "user-custom.jar")
            .unwrap();
        assert_eq!(custom_entry.status, UpdateItemStatus::Untracked);

        let key = preview
            .check
            .entries
            .iter()
            .find(|e| e.pin == PinMode::Version)
            .unwrap()
            .entry_key
            .clone();
        let mut request = PlanUpdatesRequest {
            revision: Uuid::new_v4(),
            profile_id: pid,
            scope: UpdateScope::Single { entry_key: key },
            policy: PreviewPolicyInput::default(),
            ignored_versions: vec![],
            target_overrides: vec![],
            java_version: None,
            side: None,
            datapack_world: None,
            relationship_choices: vec![],
            confirmations: vec![],
        };
        let protected = h
            .updates
            .plan_profile_updates(
                request.clone(),
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!protected.can_apply);
        request.confirmations = protected
            .plan
            .actions
            .iter()
            .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
            .collect();
        assert!(!request.confirmations.is_empty());
        let approved = h
            .updates
            .plan_profile_updates(request, providers, vec![], &h.storage, &h.jobs)
            .await
            .unwrap();
        assert!(approved.can_apply, "{:?}", approved.blocked_reasons);
        h.updates
            .apply_profile_updates(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: approved.plan.revision,
                    expected_freshness: approved.plan.freshness,
                },
                &h.engine,
            )
            .await
            .unwrap();
        let saved = fs::read_to_string(dirs.root.join("lockfile.json")).unwrap();
        let LockfileLoadOutcome::Valid(updated) = parse_lockfile_str(&saved, profile_id) else {
            panic!("updated lockfile")
        };
        assert!(
            updated.entries.iter().any(
                |e| e.version == Some(mr_version("pinned_mod_v2")) && e.pin == PinMode::Version
            )
        );
    });
}

#[test]
fn single_update_batch_update_new_and_changed_deps_and_dedup_cache() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let a1 = make_jar_bytes("a1");
        let a2 = make_jar_bytes("a2");
        let lib1 = make_jar_bytes("lib1");
        let lib2 = make_jar_bytes("lib2");
        let newdep = make_jar_bytes("newdep");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/a1.jar".into(), a1.clone()),
            ("/a2.jar".into(), a2.clone()),
            ("/lib1.jar".into(), lib1.clone()),
            ("/lib2.jar".into(), lib2.clone()),
            ("/newdep.jar".into(), newdep.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        mr.add_version(
            mr_project("libx"),
            make_version(
                mr_project("libx"),
                mr_version("lib1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("lib1", "lib1"),
                "libx-1.0.0.jar",
                &lib1,
                srv.url("/lib1.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("libx"),
            make_version(
                mr_project("libx"),
                mr_version("lib2"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("lib2", "lib2"),
                "libx-2.0.0.jar",
                &lib2,
                srv.url("/lib2.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("newdep"),
            make_version(
                mr_project("newdep"),
                mr_version("nd1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("nd1", "nd1"),
                "newdep-1.0.0.jar",
                &newdep,
                srv.url("/newdep.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("a1", "a1"),
                "moda-1.0.0.jar",
                &a1,
                srv.url("/a1.jar"),
            )],
            vec![Dependency {
                origin: mr_version("a1"),
                origin_file: None,
                kind: DependencyKind::Required,
                target_project: Some(mr_project("libx")),
                target_version: None,
                filename: None,
                constraint: Some("<2.0.0".to_owned()),
                provenance: Provenance::default(),
            }],
        );
        // ModA 2.0.0 upgrades LibX to >=2.0.0 and adds a brand-new required dependency `newdep`!
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a2"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("a2", "a2"),
                "moda-2.0.0.jar",
                &a2,
                srv.url("/a2.jar"),
            )],
            vec![
                Dependency {
                    origin: mr_version("a2"),
                    origin_file: None,
                    kind: DependencyKind::Required,
                    target_project: Some(mr_project("libx")),
                    target_version: None,
                    filename: None,
                    constraint: Some(">=2.0.0".to_owned()),
                    provenance: Provenance::default(),
                },
                Dependency {
                    origin: mr_version("a2"),
                    origin_file: None,
                    kind: DependencyKind::Required,
                    target_project: Some(mr_project("newdep")),
                    target_version: None,
                    filename: None,
                    constraint: Some(">=1.0.0".to_owned()),
                    provenance: Provenance::default(),
                },
            ],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![PreviewSelectionInput {
                project: mr_project("moda"),
                version: mr_version("a1"),
                file: None,
                kind: Some(ContentKind::Mod),
            }],
            &providers,
        )
        .await;

        mr.versions_calls.store(0, Ordering::Release);
        mr.details_calls.store(0, Ordering::Release);

        let check = h
            .updates
            .check_profile_updates(
                CheckUpdatesRequest {
                    profile_id: pid,
                    entry_keys: None,
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    java_version: None,
                    side: None,
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        let moda_key = check
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("moda")))
            .unwrap()
            .entry_key
            .clone();

        let preview = h
            .updates
            .plan_profile_updates(
                PlanUpdatesRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    scope: UpdateScope::Single {
                        entry_key: moda_key.clone(),
                    },
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    target_overrides: vec![],
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        let mut preview = preview;
        let mut all_confs = Vec::new();
        for _ in 0..3 {
            if preview.can_apply
                || !preview
                    .blocked_reasons
                    .iter()
                    .any(|r| r == "confirmation_required")
            {
                break;
            }
            for a in &preview.plan.actions {
                if let Some(c) = &a.confirmation
                    && !all_confs.contains(&c.token)
                {
                    all_confs.push(c.token.clone());
                }
            }
            preview = h
                .updates
                .plan_profile_updates(
                    PlanUpdatesRequest {
                        revision: preview.plan.revision,
                        profile_id: pid,
                        scope: UpdateScope::Single {
                            entry_key: moda_key.clone(),
                        },
                        policy: PreviewPolicyInput::default(),
                        ignored_versions: vec![],
                        target_overrides: vec![],
                        java_version: None,
                        side: None,
                        datapack_world: None,
                        relationship_choices: vec![],
                        confirmations: all_confs.clone(),
                    },
                    providers.clone(),
                    vec![],
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap();
        }
        assert!(preview.can_apply, "blocked: {:?}", preview.blocked_reasons);
        assert_eq!(preview.summary.upgrades_count, 1);
        assert_eq!(preview.summary.changed_dependencies_count, 1);
        assert_eq!(preview.summary.new_dependencies_count, 1);

        let tx = h
            .updates
            .apply_profile_updates(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: preview.plan.revision,
                    expected_freshness: preview.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap();
        assert_eq!(tx.state, InstallTransactionState::Completed);

        let dirs = h
            .storage
            .paths()
            .verify_profile_dir(ProfileId::from_uuid(pid).unwrap())
            .unwrap();
        assert!(dirs.game.join("mods/moda-2.0.0.jar").is_file());
        assert!(dirs.game.join("mods/libx-2.0.0.jar").is_file());
        assert!(dirs.game.join("mods/newdep-1.0.0.jar").is_file());
        assert!(!dirs.game.join("mods/moda-1.0.0.jar").exists());
        assert!(!dirs.game.join("mods/libx-1.0.0.jar").exists());
        assert!(
            mr.versions_calls.load(Ordering::Acquire) <= 12,
            "expected deduplicated versions requests, got {}",
            mr.versions_calls.load(Ordering::Acquire)
        );
        assert!(
            mr.details_calls.load(Ordering::Acquire) <= 16,
            "expected deduplicated details requests, got {}",
            mr.details_calls.load(Ordering::Acquire)
        );
    });
}

#[test]
fn batch_update_detects_pairwise_conflict_when_updates_conflict_together() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let a1 = make_jar_bytes("a1");
        let a2 = make_jar_bytes("a2");
        let b1 = make_jar_bytes("b1");
        let b2 = make_jar_bytes("b2");
        let l1 = make_jar_bytes("l1");
        let l2 = make_jar_bytes("l2");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/a1.jar".into(), a1.clone()),
            ("/a2.jar".into(), a2.clone()),
            ("/b1.jar".into(), b1.clone()),
            ("/b2.jar".into(), b2.clone()),
            ("/l1.jar".into(), l1.clone()),
            ("/l2.jar".into(), l2.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        mr.add_version(
            mr_project("libx"),
            make_version(
                mr_project("libx"),
                mr_version("l1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("l1", "l1"),
                "libx-1.0.0.jar",
                &l1,
                srv.url("/l1.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("libx"),
            make_version(
                mr_project("libx"),
                mr_version("l2"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("l2", "l2"),
                "libx-2.0.0.jar",
                &l2,
                srv.url("/l2.jar"),
            )],
            vec![],
        );
        // ModA 1.0 & ModB 1.0 both work with LibX 1.0
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("a1", "a1"),
                "moda-1.0.0.jar",
                &a1,
                srv.url("/a1.jar"),
            )],
            vec![Dependency {
                origin: mr_version("a1"),
                origin_file: None,
                kind: DependencyKind::Required,
                target_project: Some(mr_project("libx")),
                target_version: None,
                filename: None,
                constraint: Some(">=1.0.0".to_owned()),
                provenance: Provenance::default(),
            }],
        );
        // ModA 2.0 requires LibX >= 2.0
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a2"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("a2", "a2"),
                "moda-2.0.0.jar",
                &a2,
                srv.url("/a2.jar"),
            )],
            vec![Dependency {
                origin: mr_version("a2"),
                origin_file: None,
                kind: DependencyKind::Required,
                target_project: Some(mr_project("libx")),
                target_version: None,
                filename: None,
                constraint: Some(">=2.0.0".to_owned()),
                provenance: Provenance::default(),
            }],
        );
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("b1", "b1"),
                "modb-1.0.0.jar",
                &b1,
                srv.url("/b1.jar"),
            )],
            vec![Dependency {
                origin: mr_version("b1"),
                origin_file: None,
                kind: DependencyKind::Required,
                target_project: Some(mr_project("libx")),
                target_version: None,
                filename: None,
                constraint: Some("<2.0.0".to_owned()),
                provenance: Provenance::default(),
            }],
        );
        // ModB 2.0 requires LibX < 2.0 — so ModA 2.0 + ModB 2.0 conflict together!
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b2"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("b2", "b2"),
                "modb-2.0.0.jar",
                &b2,
                srv.url("/b2.jar"),
            )],
            vec![Dependency {
                origin: mr_version("b2"),
                origin_file: None,
                kind: DependencyKind::Required,
                target_project: Some(mr_project("libx")),
                target_version: None,
                filename: None,
                constraint: Some("<2.0.0".to_owned()),
                provenance: Provenance::default(),
            }],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: mr_project("moda"),
                    version: mr_version("a1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("modb"),
                    version: mr_version("b1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        let check = h
            .updates
            .check_profile_updates(
                CheckUpdatesRequest {
                    profile_id: pid,
                    entry_keys: None,
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    java_version: None,
                    side: None,
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        let key_a = check
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("moda")))
            .unwrap()
            .entry_key
            .clone();
        let key_b = check
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("modb")))
            .unwrap()
            .entry_key
            .clone();

        let batch_preview = h
            .updates
            .plan_profile_updates(
                PlanUpdatesRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    scope: UpdateScope::Selected {
                        entry_keys: vec![key_a, key_b],
                    },
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    target_overrides: vec![],
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers,
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        assert!(!batch_preview.can_apply);
        assert_eq!(
            batch_preview.plan.status,
            crate::preview::PlanStatusDto::Blocked
        );
    });
}

#[test]
fn unavailable_source_and_manual_route_never_auto_download() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let b1 = make_jar_bytes("cf1");
        let b2 = make_jar_bytes("mr1");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/cf1.jar".into(), b1.clone()),
            ("/mr1.jar".into(), b2.clone()),
        ]));

        let cf = MockProvider::new(Source::Curseforge);
        cf.add_version(
            cf_project(10),
            make_version(
                cf_project(10),
                cf_version(100),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                cf_file_id(100, 1000),
                "cf-1.0.0.jar",
                &b1,
                srv.url("/cf1.jar"),
            )],
            vec![],
        );
        // CurseForge 2.0.0 is distribution restricted (Manual only!)
        cf.add_version(
            cf_project(10),
            make_version(
                cf_project(10),
                cf_version(101),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![File {
                id: cf_file_id(101, 1001),
                filename: "cf-2.0.0.jar".to_owned(),
                size_bytes: Some(1234),
                hashes: None,
                primary: Some(true),
                download: DownloadAccess::Manual {
                    official_url: "https://www.curseforge.com/minecraft/mc-mods/test/files/1001"
                        .to_owned(),
                },
                provenance: Provenance::default(),
            }],
            vec![],
        );

        let mr = MockProvider::new(Source::Modrinth);
        mr.add_version(
            mr_project("mrmod"),
            make_version(
                mr_project("mrmod"),
                mr_version("m1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("m1", "m1"),
                "mr-1.0.0.jar",
                &b2,
                srv.url("/mr1.jar"),
            )],
            vec![],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone(), cf.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: cf_project(10),
                    version: cf_version(100),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("mrmod"),
                    version: mr_version("m1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        // Simulate Modrinth outage while CurseForge stays responsive
        *mr.fail_projects.lock().unwrap() = Some(SourceError::Unavailable);

        let check = h
            .updates
            .check_profile_updates(
                CheckUpdatesRequest {
                    profile_id: pid,
                    entry_keys: None,
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    java_version: None,
                    side: None,
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        let mr_item = check
            .entries
            .iter()
            .find(|e| e.current_project == Some(mr_project("mrmod")))
            .unwrap();
        assert_eq!(mr_item.status, UpdateItemStatus::MetadataUnavailable);
        let cf_item = check
            .entries
            .iter()
            .find(|e| e.current_project == Some(cf_project(10)))
            .unwrap();
        assert_eq!(cf_item.status, UpdateItemStatus::ManualRoute);
        assert!(!cf_item.auto_selectable);

        let plan = h
            .updates
            .plan_profile_updates(
                PlanUpdatesRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    scope: UpdateScope::Single {
                        entry_key: cf_item.entry_key.clone(),
                    },
                    policy: PreviewPolicyInput::default(),
                    ignored_versions: vec![],
                    target_overrides: vec![],
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers,
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!plan.can_apply);
    });
}

#[test]
fn minecraft_migration_creates_safety_backup_preserves_worlds_and_updates_environment() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.20.1", ProfileLoader::Fabric).await;

        let a_old = make_jar_bytes("a_old");
        let a_new = make_jar_bytes("a_new");
        let b_down = make_jar_bytes("b_down");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/a_old.jar".into(), a_old.clone()),
            ("/a_new.jar".into(), a_new.clone()),
            ("/b_down.jar".into(), b_down.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a_old"),
                Some("1.0.0"),
                &["1.20.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("a_old", "a_old"),
                "moda-1.0.0.jar",
                &a_old,
                srv.url("/a_old.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a_new"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("a_new", "a_new"),
                "moda-2.0.0.jar",
                &a_new,
                srv.url("/a_new.jar"),
            )],
            vec![],
        );
        // ModB has 2.0.0 for 1.20.1 and 1.5.0 for 1.21.1 -> tests downgrade during migration!
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b_old"),
                Some("2.0.0"),
                &["1.20.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("b_old", "b_old"),
                "modb-2.0.0.jar",
                &a_old,
                srv.url("/a_old.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("modb"),
            make_version(
                mr_project("modb"),
                mr_version("b_down"),
                Some("1.5.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(150),
            ),
            vec![make_direct_file(
                mr_file_id("b_down", "b_down"),
                "modb-1.5.0.jar",
                &b_down,
                srv.url("/b_down.jar"),
            )],
            vec![],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.20.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: mr_project("moda"),
                    version: mr_version("a_old"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("modb"),
                    version: mr_version("b_old"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        // Create a world & config before migration
        let profile_id = ProfileId::from_uuid(pid).unwrap();
        let dirs = h.storage.paths().verify_profile_dir(profile_id).unwrap();
        fs::create_dir_all(dirs.game.join("saves/MyWorld")).unwrap();
        fs::write(
            dirs.game.join("saves/MyWorld/level.dat"),
            b"world-bytes-preserved",
        )
        .unwrap();
        fs::write(dirs.game.join("config/moda.toml"), b"setting = true\n").unwrap();

        let preview = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Fabric,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        assert!(preview.world_safety.saves_preserved);
        assert!(preview.world_safety.config_preserved);
        assert!(!preview.world_safety.auto_conversion_performed);
        assert!(!preview.world_safety.world_compatibility_guaranteed);
        assert_eq!(preview.world_safety.world_count, 1);
        assert_eq!(preview.summary.upgrade_count, 1);
        assert_eq!(preview.summary.downgrade_count, 1);

        // Profile in DB is NOT changed until apply succeeds!
        assert_eq!(
            h.storage.profiles().get(pid).await.unwrap().game_version,
            "1.20.1"
        );

        let preview = if !preview.can_apply
            && preview
                .blocked_reasons
                .iter()
                .any(|r| r == "confirmation_required")
        {
            let confs: Vec<_> = preview
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            h.updates
                .preview_profile_migration(
                    ProfileMigrationRequest {
                        revision: preview.plan.revision,
                        profile_id: pid,
                        target_game_version: "1.21.1".to_owned(),
                        target_loader: ProfileLoader::Fabric,
                        target_loader_version: None,
                        java_version: None,
                        side: None,
                        datapack_world: None,
                        policy: PreviewPolicyInput::default(),
                        decisions: vec![],
                        relationship_choices: vec![],
                        confirmations: confs,
                    },
                    providers.clone(),
                    vec![],
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap()
        } else {
            preview
        };
        assert!(preview.can_apply);

        let tx = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: preview.plan.revision,
                    expected_freshness: preview.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap();
        assert_eq!(tx.state, InstallTransactionState::Completed);

        let updated_profile = h.storage.profiles().get(pid).await.unwrap();
        assert_eq!(updated_profile.game_version, "1.21.1");
        assert_eq!(updated_profile.loader, ProfileLoader::Fabric);
        assert_eq!(
            fs::read(dirs.game.join("saves/MyWorld/level.dat")).unwrap(),
            b"world-bytes-preserved"
        );
        assert_eq!(
            fs::read(dirs.game.join("config/moda.toml")).unwrap(),
            b"setting = true\n"
        );

        let backups = h
            .updates
            .list_profile_backups(pid, &h.storage)
            .await
            .unwrap();
        assert_eq!(backups.len(), 1);
        assert!(!backups[0].world_compatibility_guaranteed);
        assert!(backups[0].file_count >= 3); // lockfile + level.dat + moda.toml
    });
}

#[test]
fn loader_migration_handles_cross_loader_alternatives_and_disabling_incompatible_mods() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let fab_only = make_jar_bytes("fabonly");
        let shared_fab = make_jar_bytes("sharedfab");
        let shared_neo = make_jar_bytes("sharedneo");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/fabonly.jar".into(), fab_only.clone()),
            ("/sharedfab.jar".into(), shared_fab.clone()),
            ("/sharedneo.jar".into(), shared_neo.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        let cf = MockProvider::new(Source::Curseforge);
        mr.add_version(
            mr_project("fabonly"),
            make_version(
                mr_project("fabonly"),
                mr_version("fo1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("fo1", "fo1"),
                "fabonly-1.0.0.jar",
                &fab_only,
                srv.url("/fabonly.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("shared"),
            make_version(
                mr_project("shared"),
                mr_version("sf1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("sf1", "sf1"),
                "shared-fabric-1.0.0.jar",
                &shared_fab,
                srv.url("/sharedfab.jar"),
            )],
            vec![],
        );
        // CurseForge project 42 is confirmed canonical match for `shared` and supports NeoForge!
        cf.add_version(
            cf_project(42),
            make_version(
                cf_project(42),
                cf_version(420),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::NeoForge],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                cf_file_id(420, 4200),
                "shared-neoforge-1.0.0.jar",
                &shared_neo,
                srv.url("/sharedneo.jar"),
            )],
            vec![],
        );

        let shared_mr_proj: Project = serde_json::from_value(serde_json::json!({
        "id": {"source": "modrinth", "id": "shared"},
        "title": "Shared Mod",
        "slug": "shared",
        "kinds": ["mod"],
        "provenance": {
            "fetched_at_unix_ms": 100,
            "source_metadata": {"wiki_url": "https://www.curseforge.com/minecraft/mc-mods/shared"}
        }
    }))
    .unwrap();
        let shared_cf_proj: Project = serde_json::from_value(serde_json::json!({
            "id": {"source": "curseforge", "id": 42},
            "title": "Shared Mod",
            "slug": "shared",
            "kinds": ["mod"],
            "provenance": {
                "fetched_at_unix_ms": 100,
                "official_url": "https://www.curseforge.com/minecraft/mc-mods/shared",
                "source_metadata": {"wikiUrl": "https://modrinth.com/mod/shared"}
            }
        }))
        .unwrap();
        mr.set_project(shared_mr_proj.clone());
        cf.set_project(shared_cf_proj.clone());
        let memberships = CatalogMatching::new(100).observe(&[shared_mr_proj, shared_cf_proj]);
        assert_eq!(memberships.len(), 1);
        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone(), cf.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![
                PreviewSelectionInput {
                    project: mr_project("fabonly"),
                    version: mr_version("fo1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
                PreviewSelectionInput {
                    project: mr_project("shared"),
                    version: mr_version("sf1"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                },
            ],
            &providers,
        )
        .await;

        // 1. Initial migration preview without disabling `fabonly` -> partially blocked (`ManualResolution`)
        let mig1 = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::NeoForge,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput {
                        allow_source_alternatives: true,
                        ..PreviewPolicyInput::default()
                    },
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                memberships.clone(),
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        assert!(!mig1.can_apply);
        assert!(mig1.environment_comparison.cross_loader_transition);
        let fo = mig1
            .items
            .iter()
            .find(|i| i.filename == "fabonly-1.0.0.jar")
            .unwrap();
        assert_eq!(fo.status, MigrationItemStatus::ManualResolution);
        let sh = mig1
            .items
            .iter()
            .find(|i| i.filename == "shared-fabric-1.0.0.jar")
            .unwrap();
        assert_eq!(sh.status, MigrationItemStatus::ReplaceWithAlternative);
        assert!(sh.confirmation_required);

        // 2. User chooses Disable for `fabonly`; because `decisions` changed `removals`, obtain fresh
        //    confirmation tokens bound to the Disable decision and confirm!
        let mig2 = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::NeoForge,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput {
                        allow_source_alternatives: true,
                        ..PreviewPolicyInput::default()
                    },
                    decisions: vec![MigrationEntryDecision {
                        entry_key: fo.entry_key.clone(),
                        decision: MigrationDecision::Disable,
                    }],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                memberships.clone(),
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        let mig2 = if !mig2.can_apply
            && mig2
                .blocked_reasons
                .iter()
                .any(|r| r == "confirmation_required")
        {
            let confs: Vec<_> = mig2
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            h.updates
                .preview_profile_migration(
                    ProfileMigrationRequest {
                        revision: mig2.plan.revision,
                        profile_id: pid,
                        target_game_version: "1.21.1".to_owned(),
                        target_loader: ProfileLoader::NeoForge,
                        target_loader_version: None,
                        java_version: None,
                        side: None,
                        datapack_world: None,
                        policy: PreviewPolicyInput {
                            allow_source_alternatives: true,
                            ..PreviewPolicyInput::default()
                        },
                        decisions: vec![MigrationEntryDecision {
                            entry_key: fo.entry_key.clone(),
                            decision: MigrationDecision::Disable,
                        }],
                        relationship_choices: vec![],
                        confirmations: confs,
                    },
                    providers,
                    memberships,
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap()
        } else {
            mig2
        };
        assert!(mig2.can_apply);

        let tx = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: mig2.plan.revision,
                    expected_freshness: mig2.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap();
        assert_eq!(tx.state, InstallTransactionState::Completed);

        let dirs = h
            .storage
            .paths()
            .verify_profile_dir(ProfileId::from_uuid(pid).unwrap())
            .unwrap();
        assert!(dirs.game.join("mods/fabonly-1.0.0.jar.disabled").is_file());
        assert!(!dirs.game.join("mods/fabonly-1.0.0.jar").exists());
        assert!(dirs.game.join("mods/shared-neoforge-1.0.0.jar").is_file());
        assert_eq!(
            h.storage.profiles().get(pid).await.unwrap().loader,
            ProfileLoader::NeoForge
        );
    });
}

#[test]
fn migration_fault_recovery_and_stale_plan_rejection() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.20.1", ProfileLoader::Fabric).await;

        let a_old = make_jar_bytes("a_old");
        let a_new = make_jar_bytes("a_new");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/a_old.jar".into(), a_old.clone()),
            ("/a_new.jar".into(), a_new.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a_old"),
                Some("1.0.0"),
                &["1.20.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("a_old", "a_old"),
                "moda-1.0.0.jar",
                &a_old,
                srv.url("/a_old.jar"),
            )],
            vec![],
        );
        mr.add_version(
            mr_project("moda"),
            make_version(
                mr_project("moda"),
                mr_version("a_new"),
                Some("2.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                mr_file_id("a_new", "a_new"),
                "moda-2.0.0.jar",
                &a_new,
                srv.url("/a_new.jar"),
            )],
            vec![],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone()];
        h.install_initial(
            pid,
            "1.20.1",
            Loader::Fabric,
            vec![PreviewSelectionInput {
                project: mr_project("moda"),
                version: mr_version("a_old"),
                file: None,
                kind: Some(ContentKind::Mod),
            }],
            &providers,
        )
        .await;

        let profile_id = ProfileId::from_uuid(pid).unwrap();
        let dirs = h.storage.paths().verify_profile_dir(profile_id).unwrap();
        fs::create_dir_all(dirs.game.join("saves/World1")).unwrap();
        fs::write(dirs.game.join("saves/World1/level.dat"), b"world1").unwrap();

        // 1. Fault during apply -> rolls back cleanly, restores original game_version & mod!
        let preview = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Fabric,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        let preview = if !preview.can_apply
            && preview
                .blocked_reasons
                .iter()
                .any(|r| r == "confirmation_required")
        {
            let confs: Vec<_> = preview
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            h.updates
                .preview_profile_migration(
                    ProfileMigrationRequest {
                        revision: preview.plan.revision,
                        profile_id: pid,
                        target_game_version: "1.21.1".to_owned(),
                        target_loader: ProfileLoader::Fabric,
                        target_loader_version: None,
                        java_version: None,
                        side: None,
                        datapack_world: None,
                        policy: PreviewPolicyInput::default(),
                        decisions: vec![],
                        relationship_choices: vec![],
                        confirmations: confs,
                    },
                    providers.clone(),
                    vec![],
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap()
        } else {
            preview
        };
        assert!(preview.can_apply);

        h.faults.set(Some(FaultPoint::AfterFsApplied));
        let err = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: preview.plan.revision,
                    expected_freshness: preview.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap_err();
        assert!(!err.code_eq_for_test(ErrorCode::ProfileNeedsRepair));
        h.faults.set(None);

        let after_rb = h.storage.profiles().get(pid).await.unwrap();
        assert_eq!(after_rb.game_version, "1.20.1");
        assert_eq!(after_rb.state, ProfileState::Ready);
        assert!(dirs.game.join("mods/moda-1.0.0.jar").is_file());
        assert!(!dirs.game.join("mods/moda-2.0.0.jar").exists());
        assert_eq!(
            fs::read(dirs.game.join("saves/World1/level.dat")).unwrap(),
            b"world1"
        );

        // 2. Unconfirmed / can_apply == false preview MUST NOT be executable via apply_profile_migration!
        let preview2 = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Fabric,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(preview2.can_apply);

        // Blocked (`can_apply == false`) migration preview MUST NOT be cached/executable!
        let blocked_mig = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Vanilla,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!blocked_mig.can_apply);
        let blocked_err = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: blocked_mig.plan.revision,
                    expected_freshness: blocked_mig.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap_err();
        assert!(blocked_err.code_eq_for_test(ErrorCode::PlanStale));

        // 3. Stale plan check: add a file before applying preview2 -> rejected as PLAN_STALE without mutating!
        fs::write(
            dirs.game.join("mods/late-addition.jar"),
            make_jar_bytes("late"),
        )
        .unwrap();
        let stale_err = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: preview2.plan.revision,
                    expected_freshness: preview2.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap_err();
        assert!(stale_err.code_eq_for_test(ErrorCode::PlanStale));
        fs::remove_file(dirs.game.join("mods/late-addition.jar")).unwrap();

        // 4. Now apply with fresh plan and crash right BeforeSqliteCommit, then recover!
        let preview3 = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Fabric,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();

        let preview3 = if !preview3.can_apply
            && preview3
                .blocked_reasons
                .iter()
                .any(|r| r == "confirmation_required")
        {
            let confs: Vec<_> = preview3
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            h.updates
                .preview_profile_migration(
                    ProfileMigrationRequest {
                        revision: preview3.plan.revision,
                        profile_id: pid,
                        target_game_version: "1.21.1".to_owned(),
                        target_loader: ProfileLoader::Fabric,
                        target_loader_version: None,
                        java_version: None,
                        side: None,
                        datapack_world: None,
                        policy: PreviewPolicyInput::default(),
                        decisions: vec![],
                        relationship_choices: vec![],
                        confirmations: confs,
                    },
                    providers,
                    vec![],
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap()
        } else {
            preview3
        };
        assert!(preview3.can_apply);

        h.faults.set(Some(FaultPoint::BeforeSqliteCommit));
        let crash_err = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: preview3.plan.revision,
                    expected_freshness: preview3.plan.freshness.clone(),
                },
                &h.engine,
            )
            .await
            .unwrap_err();
        assert!(crash_err.code_eq_for_test(ErrorCode::InstallStorageFailed));
        h.faults.set(None);
        assert_eq!(
            h.storage.profiles().get(pid).await.unwrap().state,
            ProfileState::NeedsRepair
        );

        let rec = h.engine.recover_profile(pid).await.unwrap().unwrap();
        assert_eq!(rec.profile_state, ProfileState::Ready);
        let final_profile = h.storage.profiles().get(pid).await.unwrap();
        assert_eq!(final_profile.game_version, "1.21.1");
        assert_eq!(final_profile.state, ProfileState::Ready);
        assert!(dirs.game.join("mods/moda-2.0.0.jar").is_file());
        assert_eq!(
            fs::read(dirs.game.join("saves/World1/level.dat")).unwrap(),
            b"world1"
        );
    });
}

#[test]
fn migration_rejects_same_title_without_evidence_and_handles_locks_and_corrupted_backup() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;

        let fab_jar = make_jar_bytes("sometitle_fab");
        let neo_jar = make_jar_bytes("sometitle_neo");
        let srv = LocalHttpServer::start(BTreeMap::from([
            ("/fab.jar".into(), fab_jar.clone()),
            ("/neo.jar".into(), neo_jar.clone()),
        ]));

        let mr = MockProvider::new(Source::Modrinth);
        let cf = MockProvider::new(Source::Curseforge);
        // Identical titles, NO cross-source links -> Matching Engine refuses to merge!
        let mr_same: Project = serde_json::from_value(serde_json::json!({
            "id": {"source": "modrinth", "id": "same-title"},
            "title": "Cool Graphics Mod",
            "slug": "cool-graphics",
            "kinds": ["mod"],
            "provenance": {"fetched_at_unix_ms": 100, "source_metadata": {}}
        }))
        .unwrap();
        let cf_same: Project = serde_json::from_value(serde_json::json!({
            "id": {"source": "curseforge", "id": 99},
            "title": "Cool Graphics Mod",
            "slug": "cool-graphics-other",
            "kinds": ["mod"],
            "provenance": {"fetched_at_unix_ms": 100, "source_metadata": {}}
        }))
        .unwrap();
        mr.set_project(mr_same.clone());
        cf.set_project(cf_same.clone());
        let memberships = CatalogMatching::new(100).observe(&[mr_same, cf_same]);
        assert!(memberships.is_empty());

        mr.add_version(
            mr_project("same-title"),
            make_version(
                mr_project("same-title"),
                mr_version("st1"),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::Fabric],
                ReleaseChannel::Release,
                Some(100),
            ),
            vec![make_direct_file(
                mr_file_id("st1", "st1"),
                "cool-fabric-1.0.0.jar",
                &fab_jar,
                srv.url("/fab.jar"),
            )],
            vec![],
        );
        cf.add_version(
            cf_project(99),
            make_version(
                cf_project(99),
                cf_version(990),
                Some("1.0.0"),
                &["1.21.1"],
                &[Loader::NeoForge],
                ReleaseChannel::Release,
                Some(200),
            ),
            vec![make_direct_file(
                cf_file_id(990, 9900),
                "cool-neoforge-1.0.0.jar",
                &neo_jar,
                srv.url("/neo.jar"),
            )],
            vec![],
        );

        let providers: Vec<Arc<dyn ContentProvider>> = vec![mr.clone(), cf.clone()];
        h.install_initial(
            pid,
            "1.21.1",
            Loader::Fabric,
            vec![PreviewSelectionInput {
                project: mr_project("same-title"),
                version: mr_version("st1"),
                file: None,
                kind: Some(ContentKind::Mod),
            }],
            &providers,
        )
        .await;

        // 1. Migrating Fabric -> NeoForge must NOT use CF project 99 merely by matching title!
        let mig_neo = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::NeoForge,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                memberships,
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!mig_neo.can_apply);
        assert_eq!(
            mig_neo.items[0].status,
            MigrationItemStatus::ManualResolution
        );

        // 2. Migrating Fabric -> Vanilla also refuses mod keeping without disable/remove decision!
        let mig_vanilla = h
            .updates
            .preview_profile_migration(
                ProfileMigrationRequest {
                    revision: Uuid::new_v4(),
                    profile_id: pid,
                    target_game_version: "1.21.1".to_owned(),
                    target_loader: ProfileLoader::Vanilla,
                    target_loader_version: None,
                    java_version: None,
                    side: None,
                    datapack_world: None,
                    policy: PreviewPolicyInput::default(),
                    decisions: vec![],
                    relationship_choices: vec![],
                    confirmations: vec![],
                },
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!mig_vanilla.can_apply);
        assert_eq!(
            mig_vanilla.items[0].status,
            MigrationItemStatus::ManualResolution
        );

        // 3. Cancellation & Concurrency lock check
        let cancel_rev = Uuid::new_v4();
        assert!(!h.updates.cancel_plan(cancel_rev));
        let decision_request = |decision| ProfileMigrationRequest {
            revision: cancel_rev,
            profile_id: pid,
            target_game_version: "1.21.1".to_owned(),
            target_loader: ProfileLoader::Vanilla,
            target_loader_version: None,
            java_version: None,
            side: None,
            datapack_world: None,
            policy: PreviewPolicyInput::default(),
            decisions: vec![MigrationEntryDecision {
                entry_key: mig_vanilla.items[0].entry_key.clone(),
                decision,
            }],
            relationship_choices: vec![],
            confirmations: vec![],
        };
        for decision in [MigrationDecision::Keep, MigrationDecision::Remove] {
            let other = h
                .updates
                .preview_profile_migration(
                    decision_request(decision.clone()),
                    providers.clone(),
                    vec![],
                    &h.storage,
                    &h.jobs,
                )
                .await
                .unwrap();
            if matches!(decision, MigrationDecision::Keep) {
                assert!(!other.can_apply);
                assert!(
                    !other.items[0]
                        .available_decisions
                        .contains(&MigrationDecisionKind::Keep)
                );
            } else {
                let disabled = h
                    .updates
                    .preview_profile_migration(
                        decision_request(MigrationDecision::Disable),
                        providers.clone(),
                        vec![],
                        &h.storage,
                        &h.jobs,
                    )
                    .await
                    .unwrap();
                assert_ne!(other.snapshot_fingerprint, disabled.snapshot_fingerprint);
            }
        }
        let preview_disable = h
            .updates
            .preview_profile_migration(
                decision_request(MigrationDecision::Disable),
                providers,
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(preview_disable.can_apply);

        {
            let prof = h.storage.profiles().get(pid).await.unwrap();
            let running = h
                .storage
                .profiles()
                .transition_state(pid, prof.revision, ProfileState::Running, "test")
                .await
                .unwrap();
            let locked_err = h
                .updates
                .apply_profile_migration(
                    ApplyPlannedActionRequest {
                        profile_id: pid,
                        plan_revision: preview_disable.plan.revision,
                        expected_freshness: preview_disable.plan.freshness.clone(),
                    },
                    &h.engine,
                )
                .await
                .unwrap_err();
            assert!(locked_err.code_eq_for_test(ErrorCode::ProfileLocked));
            h.storage
                .profiles()
                .transition_state(pid, running.revision, ProfileState::Ready, "test")
                .await
                .unwrap();
        }

        // 4. Backup verification rejects corrupted manifest!
        let prof_for_backup = h.storage.profiles().get(pid).await.unwrap();
        let backup = h
            .storage
            .paths()
            .create_profile_safety_backup(
                ProfileId::from_uuid(pid).unwrap(),
                Uuid::new_v4(),
                prof_for_backup.revision,
                "test",
                "2026-01-01T00:00:00Z",
                crate::app_paths::backups::BackupEnvironment {
                    game_version: prof_for_backup.game_version.clone(),
                    loader: prof_for_backup.loader,
                    loader_version: prof_for_backup.loader_version.clone(),
                },
                None,
            )
            .unwrap();
        let verified = h
            .storage
            .paths()
            .verify_profile_backup(
                ProfileId::from_uuid(pid).unwrap(),
                &backup.manifest_rel_path,
                &backup.manifest_sha256,
            )
            .unwrap();
        assert!(!verified.world_compatibility_guaranteed);

        let full_manifest = h
            .storage
            .paths()
            .verify_profile_dir(ProfileId::from_uuid(pid).unwrap())
            .unwrap()
            .root
            .join(&backup.manifest_rel_path);
        fs::write(&full_manifest, b"corrupted").unwrap();
        let corrupt_err = h
            .storage
            .paths()
            .verify_profile_backup(
                ProfileId::from_uuid(pid).unwrap(),
                &backup.manifest_rel_path,
                &backup.manifest_sha256,
            )
            .unwrap_err();
        assert!(corrupt_err.code_eq_for_test(ErrorCode::HashMismatch));
    });
}

trait TestErrorExt {
    fn code_eq_for_test(&self, code: ErrorCode) -> bool;
}

impl TestErrorExt for AppError {
    fn code_eq_for_test(&self, code: ErrorCode) -> bool {
        serde_json::to_value(self).ok().and_then(|v| {
            v.get("code")
                .and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok())
        }) == Some(code)
    }
}

mod lifecycle;
