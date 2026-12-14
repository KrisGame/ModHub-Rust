//! Comprehensive tests for `InstallEngine`, durable journal, archive safety,
//! Windows junction protection, cache pinning, disk budget, fault injection,
//! rollback, concurrency, and Adaptive Spatial UI progress events
//! (INST-02–05, DEP-07, DEP-09).

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use modhub::{
    dependencies::resolver::preview::{InstallPlan, PinMode, PlanStatus, RemovalRequest},
    downloads::{IntegrityLevel, RetryPolicy, UrlPolicy},
    error::ErrorCode,
    install::{ArchiveSafetyLimits, CommitStage, InstallPhase, InstallTransactionState},
    jobs::JobManager,
    lockfile::{LockfileLoadOutcome, parse_lockfile_str},
    profiles::{CreateProfileInput, ProfileLoader, ProfileState},
    providers::{
        Capabilities, Category, ContentKind, ContentProvider, Continuation, Dependency,
        DependencyKind, Distribution, DownloadAccess, ExternalKey, File, FileHash, FileId,
        GameVersion, HashAlgorithm, Loader, Operation, Page, PageRequest, Pagination, Project,
        ProjectId, Provenance, ProviderFuture, ReleaseChannel, SearchRequest, Source, SourceError,
        SourceId, Version, VersionDetails, VersionId, VersionReadScope,
    },
};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::*;
use crate::{
    app_paths::AppPaths,
    downloads_manager::{DiskSpaceChecker, DownloadConfig, DownloadManager},
    preview::{
        PreviewPolicyInput, PreviewRequest, PreviewSelectionInput, SideInput,
        execute_profile_preview_plan,
    },
    storage::Storage,
};

// ---------------------------------------------------------------------------
// Test HTTP Server & Fault / Disk Helpers
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FixedDiskSpace(Arc<AtomicU64>);

impl DiskSpaceChecker for FixedDiskSpace {
    fn available_bytes(&self, _paths: &AppPaths) -> Result<u64, AppError> {
        Ok(self.0.load(Ordering::Acquire))
    }
}

type GateWait = Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>;

struct TriggeredFaultInjector {
    fail_on: Mutex<Option<FaultPoint>>,
    notify_on_check: Option<(FaultPoint, Arc<Notify>)>,
    wait_on_check: Option<(FaultPoint, GateWait)>,
}

impl TriggeredFaultInjector {
    fn new_noop() -> Arc<Self> {
        Arc::new(Self {
            fail_on: Mutex::new(None),
            notify_on_check: None,
            wait_on_check: None,
        })
    }

    fn set_fail_on(&self, point: Option<FaultPoint>) {
        *self.fail_on.lock().unwrap() = point;
    }

    fn pause_at(
        point: FaultPoint,
        entered: Arc<Notify>,
        gate: std::sync::mpsc::Receiver<()>,
    ) -> Arc<Self> {
        Arc::new(Self {
            fail_on: Mutex::new(None),
            notify_on_check: Some((point, entered)),
            wait_on_check: Some((point, Arc::new(Mutex::new(Some(gate))))),
        })
    }
}

impl FaultInjector for TriggeredFaultInjector {
    fn check(&self, point: FaultPoint) -> Result<(), AppError> {
        if let Some((target, notify)) = &self.notify_on_check
            && *target == point
        {
            notify.notify_one();
        }
        if let Some((target, gate)) = &self.wait_on_check
            && *target == point
            && let Some(rx) = gate.lock().unwrap().take()
        {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        if let Some(target) = *self.fail_on.lock().unwrap()
            && target == point
        {
            return Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "injected_fault",
            ));
        }
        Ok(())
    }
}

type RouteHandler = Arc<dyn Fn(&str, &mut TcpStream) + Send + Sync + 'static>;

struct LocalHttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl LocalHttpServer {
    fn start_routes(routes: BTreeMap<String, Vec<u8>>) -> Self {
        let routes = Arc::new(routes);
        Self::start_handler(Arc::new(move |path, stream| {
            if let Some(body) = routes.get(path) {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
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
        }))
    }

    fn start_handler(handler: RouteHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop_bg = Arc::clone(&stop);
        let reqs_bg = Arc::clone(&requests);

        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !stop_bg.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let handler = Arc::clone(&handler);
                        let reqs = Arc::clone(&reqs_bg);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut reader = BufReader::new(&stream);
                            let mut first_line = String::new();
                            if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                                return;
                            }
                            let mut header_line = String::new();
                            while reader.read_line(&mut header_line).unwrap_or(0) > 0 {
                                if header_line == "\r\n" {
                                    break;
                                }
                                header_line.clear();
                            }
                            let path = first_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .to_owned();
                            reqs.lock().unwrap().push(path.clone());
                            handler(&path, &mut stream);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            stop,
            requests,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Fixture & Provider Helpers
// ---------------------------------------------------------------------------

fn mr_project(id: &str) -> ProjectId {
    ProjectId(SourceId::Modrinth(
        ExternalKey::try_from(id.to_owned()).unwrap(),
    ))
}

fn mr_version(id: &str) -> VersionId {
    VersionId(SourceId::Modrinth(
        ExternalKey::try_from(id.to_owned()).unwrap(),
    ))
}

fn mr_file_id(version: &str, filename: &str) -> FileId {
    FileId {
        version: mr_version(version),
        external_file: ExternalKey::try_from(filename.to_owned()).unwrap(),
    }
}

fn cf_project(id: u32) -> ProjectId {
    ProjectId(SourceId::Curseforge(std::num::NonZeroU32::new(id).unwrap()))
}

fn cf_version(id: u32) -> VersionId {
    VersionId(SourceId::Curseforge(std::num::NonZeroU32::new(id).unwrap()))
}

fn cf_file_id(id: u32, filename: &str) -> FileId {
    FileId {
        version: cf_version(id),
        external_file: ExternalKey::try_from(filename.to_owned()).unwrap(),
    }
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn make_fabric_jar(mod_id: &str, name: &str, version: &str) -> Vec<u8> {
    let json = serde_json::json!({
        "schemaVersion": 1,
        "id": mod_id,
        "name": name,
        "version": version,
        "depends": { "minecraft": "1.21.1", "fabricloader": ">=0.16.0" }
    });
    make_zip(&[("fabric.mod.json", json.to_string().as_bytes())])
}

fn make_resource_pack_zip() -> Vec<u8> {
    make_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"pack_format":34,"description":"RP"}}"#,
        ),
        ("assets/minecraft/textures/block/stone.png", b"png"),
    ])
}

fn make_shader_pack_zip() -> Vec<u8> {
    make_zip(&[("shaders/gbuffers_basic.vsh", b"void main(){}")])
}

fn activity_fixture() -> (Vec<u8>, Arc<dyn ContentProvider>) {
    let bytes = make_fabric_jar("toggle", "Toggle", "1.0.0");
    let provider = StubProvider::modrinth(vec![mr_version_details(
        "p-toggle",
        "v-toggle",
        "1.0.0",
        vec![mr_file(
            "v-toggle",
            "toggle.jar",
            &bytes,
            "https://cdn.modrinth.com/test/toggle.jar".into(),
        )],
        Vec::new(),
    )]);
    (bytes, Arc::new(provider))
}

async fn seed_activity_fixture(storage: &Storage, name: &str) -> Profile {
    let profile = storage
        .profiles()
        .create(create_fabric_profile(name))
        .await
        .unwrap();
    let dirs = storage.paths().verify_profile_dir(profile.id).unwrap();
    let (bytes, _) = activity_fixture();
    std::fs::write(dirs.game.join("mods/toggle.jar"), &bytes).unwrap();
    let lockfile = ProfileLockfile {
        schema_version: LOCKFILE_SCHEMA_VERSION,
        profile_id: profile.id,
        profile_revision: profile.revision,
        game_version: profile.game_version.clone(),
        loader: profile.loader,
        loader_version: profile.loader_version.clone(),
        generated_at: now_utc_iso(),
        entries: vec![LockfileEntry {
            entry_id: "managed:toggle".into(),
            content_kind: ContentKind::Mod,
            relative_path: "mods/toggle.jar".into(),
            filename: "toggle.jar".into(),
            enabled: true,
            origin: InstalledOrigin::Managed,
            pin: PinMode::None,
            explicit: true,
            project: Some(mr_project("p-toggle")),
            version: Some(mr_version("v-toggle")),
            file: Some(mr_file_id("v-toggle", "toggle.jar")),
            version_number: Some("1.0.0".into()),
            size_bytes: Some(bytes.len() as u64),
            hashes: LockfileHashes {
                sha256: Some(hex::encode(Sha256::digest(&bytes))),
                sha1: None,
                sha512: None,
            },
            provenance: LockfileProvenance::default(),
            installed_at: None,
        }],
    };
    std::fs::write(
        dirs.root.join("lockfile.json"),
        serde_json::to_vec(&lockfile).unwrap(),
    )
    .unwrap();
    profile
}

#[test]
fn managed_activity_is_reversible_and_rejects_stale_confirmations() {
    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, downloads, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = seed_activity_fixture(&storage, "Toggle activity").await;
        let (bytes, provider) = activity_fixture();
        let providers = [provider];
        let game = storage.paths().verify_profile_dir(profile.id).unwrap().game;
        for enabled in [false, true] {
            let input = || ActivityRequest {
                profile_id: profile.id.as_uuid(),
                entry_key: "managed:toggle".into(),
                enabled,
            };
            let preview = engine
                .preview_content_activity(input(), &providers, &[])
                .await
                .unwrap();
            assert_eq!(preview.blocked_reason, None);
            let stale = engine
                .set_content_activity(
                    SetActivityRequest {
                        activity: input(),
                        expected_revision: preview.profile_revision,
                        snapshot_fingerprint: "stale".into(),
                    },
                    &providers,
                    &[],
                )
                .await
                .unwrap_err();
            assert_eq!(error_code_of(&stale), ErrorCode::PlanStale);
            engine
                .set_content_activity(
                    SetActivityRequest {
                        activity: input(),
                        expected_revision: preview.profile_revision,
                        snapshot_fingerprint: preview.snapshot_fingerprint,
                    },
                    &providers,
                    &[],
                )
                .await
                .unwrap();
            let (current, absent) = if enabled {
                ("mods/toggle.jar", "mods/toggle.jar.disabled")
            } else {
                ("mods/toggle.jar.disabled", "mods/toggle.jar")
            };
            assert_eq!(std::fs::read(game.join(current)).unwrap(), bytes);
            assert!(!game.join(absent).exists());
            let snapshot = storage
                .profile_snapshots()
                .scan_profile(profile.id.as_uuid(), CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(snapshot.snapshot.entries[0].key, "managed:toggle");
            assert_eq!(snapshot.snapshot.entries[0].enabled, enabled);
        }
        engine.shutdown().await;
        downloads.begin_shutdown();
        jobs.shutdown().await;
    });
}

#[test]
fn activity_preview_blocks_required_direct_and_transitive_dependents() {
    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, downloads, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = seed_activity_fixture(&storage, "Dependents").await;
        let dirs = storage.paths().verify_profile_dir(profile.id).unwrap();
        let lockfile_path = dirs.root.join("lockfile.json");
        let mut lockfile: ProfileLockfile =
            serde_json::from_slice(&std::fs::read(&lockfile_path).unwrap()).unwrap();
        let (target, _) = activity_fixture();
        let mut versions = vec![mr_version_details(
            "p-toggle",
            "v-toggle",
            "1.0.0",
            vec![mr_file(
                "v-toggle",
                "toggle.jar",
                &target,
                "https://cdn.modrinth.com/test/toggle.jar".into(),
            )],
            vec![],
        )];
        for (project, version, required) in [
            ("p-middle", "v-middle", "p-toggle"),
            ("p-root", "v-root", "p-middle"),
        ] {
            let bytes = make_fabric_jar(project, project, "1.0.0");
            let filename = format!("{project}.jar");
            let relative = format!("mods/{filename}");
            std::fs::write(dirs.game.join(&relative), &bytes).unwrap();
            let mut entry = lockfile.entries[0].clone();
            entry.entry_id = format!("managed:{project}");
            entry.filename = filename.clone();
            entry.relative_path = relative;
            entry.project = Some(mr_project(project));
            entry.version = Some(mr_version(version));
            entry.file = Some(mr_file_id(version, &filename));
            entry.hashes.sha256 = Some(hex::encode(Sha256::digest(&bytes)));
            entry.size_bytes = Some(bytes.len() as u64);
            lockfile.entries.push(entry);
            versions.push(mr_version_details(
                project,
                version,
                "1.0.0",
                vec![mr_file(
                    version,
                    &filename,
                    &bytes,
                    format!("https://cdn.modrinth.com/test/{filename}"),
                )],
                vec![Dependency {
                    origin: mr_version(version),
                    origin_file: None,
                    kind: DependencyKind::Required,
                    target_project: Some(mr_project(required)),
                    target_version: None,
                    filename: None,
                    constraint: None,
                    provenance: Provenance::default(),
                }],
            ));
        }
        std::fs::write(lockfile_path, serde_json::to_vec(&lockfile).unwrap()).unwrap();
        let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(versions));
        let preview = engine
            .preview_content_activity(
                ActivityRequest {
                    profile_id: profile.id.as_uuid(),
                    entry_key: "managed:toggle".into(),
                    enabled: false,
                },
                &[provider],
                &[],
            )
            .await
            .unwrap();
        assert_eq!(preview.blocked_reason, Some("required_dependents"));
        assert_eq!(
            preview.affected_entries,
            ["managed:p-middle", "managed:p-root"]
        );
        engine.shutdown().await;
        downloads.begin_shutdown();
        jobs.shutdown().await;
    });
}

#[test]
fn local_import_records_manual_files_and_keeps_collisions_intact() {
    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, downloads, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let mut profile = storage
            .profiles()
            .create(create_fabric_profile("Local content"))
            .await
            .unwrap();
        let game = storage.paths().verify_profile_dir(profile.id).unwrap().game;
        std::fs::create_dir(game.join("saves/Build")).unwrap();
        std::fs::write(game.join("saves/Build/level.dat"), b"fixture").unwrap();
        std::fs::create_dir(game.join("saves/Unidentified")).unwrap();
        let worlds = storage.paths().list_profile_worlds(profile.id).unwrap();
        assert_eq!(
            worlds.worlds[0].status,
            crate::app_paths::worlds::WorldStatus::Valid
        );
        assert_eq!(
            worlds.worlds[1].status,
            crate::app_paths::worlds::WorldStatus::Unknown
        );
        let profile_id = profile.id.as_uuid();
        for (filename, bytes, world, target) in [
            (
                "demo.jar",
                make_fabric_jar("demo", "Demo", "1.0"),
                None,
                "mods/demo.jar",
            ),
            (
                "resources.zip",
                make_resource_pack_zip(),
                None,
                "resourcepacks/resources.zip",
            ),
            (
                "shaders.zip",
                make_shader_pack_zip(),
                None,
                "shaderpacks/shaders.zip",
            ),
            (
                "data.zip",
                make_data_pack_zip(),
                Some("Build"),
                "saves/Build/datapacks/data.zip",
            ),
        ] {
            let request = |revision| ImportLocalRequest {
                profile_id,
                expected_revision: revision,
                filename: filename.to_owned(),
                datapack_world: world.map(str::to_owned),
            };
            let result = engine
                .import_local_content(request(profile.revision), bytes.clone())
                .await
                .unwrap();
            assert_eq!(result.transaction.state, InstallTransactionState::Completed);
            assert_eq!(result.relative_path, target);
            profile = storage.profiles().get(profile.id.as_uuid()).await.unwrap();
            assert_eq!(profile.revision, result.transaction.target_revision);
            assert_eq!(
                error_code_of(
                    &engine
                        .import_local_content(request(profile.revision), bytes.clone())
                        .await
                        .err()
                        .unwrap()
                ),
                ErrorCode::InstallConflict
            );
            assert_eq!(std::fs::read(game.join(target)).unwrap(), bytes);
        }
        let resolved = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(resolved.snapshot.counts.manual, 4);
        assert!(
            resolved
                .snapshot
                .entries
                .iter()
                .all(|entry| entry.project.is_none())
        );
        for (bytes, expected) in [
            (b"PK invalid".to_vec(), ErrorCode::UnsafeArchive),
            (
                make_zip(&[("unknown.txt", b"unknown")]),
                ErrorCode::InvalidRequest,
            ),
        ] {
            let error = engine
                .import_local_content(
                    ImportLocalRequest {
                        profile_id: profile.id.as_uuid(),
                        expected_revision: profile.revision,
                        filename: "invalid.zip".into(),
                        datapack_world: None,
                    },
                    bytes,
                )
                .await
                .err()
                .unwrap();
            assert_eq!(error_code_of(&error), expected);
        }
        engine.shutdown().await;
        downloads.begin_shutdown();
        jobs.shutdown().await;
    });
}

#[test]
fn local_import_rollback_preserves_an_identical_file_created_during_apply() {
    struct ConcurrentFile {
        path: std::path::PathBuf,
        bytes: Vec<u8>,
    }
    impl FaultInjector for ConcurrentFile {
        fn check(&self, point: FaultPoint) -> Result<(), AppError> {
            if point == FaultPoint::DuringApply(0) {
                let mut file = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&self.path)
                    .unwrap();
                file.write_all(&self.bytes).unwrap();
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let paths = AppPaths::from_root(root.path()).unwrap();
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Concurrent file"))
            .await
            .unwrap();
        let target = paths
            .verify_profile_dir(profile.id)
            .unwrap()
            .game
            .join("mods/contested.jar");
        storage.close().await;
        let bytes = make_fabric_jar("contested", "Contested", "1.0.0");
        let injector = Arc::new(ConcurrentFile {
            path: target.clone(),
            bytes: bytes.clone(),
        });
        let (storage, jobs, downloads, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(injector),
        )
        .await;
        let result = engine
            .import_local_content(
                ImportLocalRequest {
                    profile_id: profile.id.as_uuid(),
                    expected_revision: profile.revision,
                    filename: "contested.jar".into(),
                    datapack_world: None,
                },
                bytes.clone(),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read(target).unwrap(), bytes);
        let current = storage.profiles().get(profile.id.as_uuid()).await.unwrap();
        assert_eq!(current.state, ProfileState::NeedsRepair);
        engine.shutdown().await;
        downloads.begin_shutdown();
        jobs.shutdown().await;
    });
}

fn make_data_pack_zip() -> Vec<u8> {
    make_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"pack_format":48,"description":"DP"}}"#,
        ),
        ("data/demo/function/tick.mcfunction", b"say hi"),
    ])
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hashes_for_file(data: &[u8]) -> Vec<FileHash> {
    vec![
        FileHash {
            algorithm: HashAlgorithm::Sha1,
            digest: ExternalKey::try_from(hex::encode(Sha1::digest(data))).unwrap(),
        },
        FileHash {
            algorithm: HashAlgorithm::Sha512,
            digest: ExternalKey::try_from(hex::encode(Sha512::digest(data))).unwrap(),
        },
    ]
}

fn mr_file(version: &str, filename: &str, data: &[u8], url: String) -> File {
    File {
        id: mr_file_id(version, filename),
        filename: filename.to_owned(),
        size_bytes: Some(data.len() as u64),
        hashes: Some(hashes_for_file(data)),
        primary: Some(true),
        download: DownloadAccess::Direct { url },
        provenance: Provenance {
            api_version: Some("v2".into()),
            fetched_at_unix_ms: Some(1_700_000_000_000),
            official_url: Some("https://modrinth.com/mod/fixture".into()),
            source_metadata: BTreeMap::from([(
                "secret_leak".into(),
                serde_json::json!("must_never_reach_sqlite_or_lockfile"),
            )]),
        },
    }
}

fn mr_version_details(
    project: &str,
    version: &str,
    version_number: &str,
    files: Vec<File>,
    deps: Vec<Dependency>,
) -> VersionDetails {
    VersionDetails {
        version: Version {
            id: mr_version(version),
            project: mr_project(project),
            name: Some(version_number.to_owned()),
            version_number: Some(version_number.to_owned()),
            game_versions: Some(vec![GameVersion(
                ExternalKey::try_from("1.21.1".to_owned()).unwrap(),
            )]),
            loaders: Some(vec![Loader::Fabric]),
            channel: Some(ReleaseChannel::Release),
            published_at_unix_ms: Some(1_700_000_000_000),
            provenance: Provenance::default(),
        },
        files,
        dependencies: deps,
    }
}

struct StubProvider {
    source: Source,
    versions_by_project: BTreeMap<ProjectId, Vec<VersionDetails>>,
}

impl StubProvider {
    fn modrinth(versions: Vec<VersionDetails>) -> Self {
        let mut by_proj: BTreeMap<ProjectId, Vec<VersionDetails>> = BTreeMap::new();
        for v in versions {
            by_proj
                .entry(v.version.project.clone())
                .or_default()
                .push(v);
        }
        Self {
            source: Source::Modrinth,
            versions_by_project: by_proj,
        }
    }

    fn curseforge(versions: Vec<VersionDetails>) -> Self {
        let mut by_proj: BTreeMap<ProjectId, Vec<VersionDetails>> = BTreeMap::new();
        for v in versions {
            by_proj
                .entry(v.version.project.clone())
                .or_default()
                .push(v);
        }
        Self {
            source: Source::Curseforge,
            versions_by_project: by_proj,
        }
    }
}

impl ContentProvider for StubProvider {
    fn source(&self) -> Source {
        self.source
    }

    fn capabilities(&self) -> &Capabilities {
        static CAPS: OnceLock<Capabilities> = OnceLock::new();
        CAPS.get_or_init(|| Capabilities {
            operations: vec![
                Operation::Versions,
                Operation::Files,
                Operation::Dependencies,
            ],
            content_kinds: vec![
                ContentKind::Mod,
                ContentKind::ResourcePack,
                ContentKind::ShaderPack,
                ContentKind::DataPack,
            ],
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
        _request: SearchRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Search)) })
    }

    fn project(&self, _id: ProjectId, _cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Project)) })
    }

    fn versions(
        &self,
        project: ProjectId,
        _page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            let items = self
                .versions_by_project
                .get(&project)
                .ok_or(SourceError::NotFound)?
                .iter()
                .map(|d| d.version.clone())
                .collect();
            Ok(Page {
                items,
                total: None,
                continuation: Continuation::End,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        version: VersionId,
        _scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            self.versions_by_project
                .values()
                .flatten()
                .find(|d| d.version.id == version)
                .map(|d| VersionDetails {
                    version: d.version.clone(),
                    files: d.files.clone(),
                    dependencies: d.dependencies.clone(),
                })
                .ok_or(SourceError::NotFound)
        })
    }

    fn files(
        &self,
        version: VersionId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            self.versions_by_project
                .values()
                .flatten()
                .find(|d| d.version.id == version)
                .map(|d| d.files.clone())
                .ok_or(SourceError::NotFound)
        })
    }

    fn dependencies(
        &self,
        version: VersionId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async move {
            self.versions_by_project
                .values()
                .flatten()
                .find(|d| d.version.id == version)
                .map(|d| d.dependencies.clone())
                .ok_or(SourceError::NotFound)
        })
    }

    fn categories(&self, _cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Categories)) })
    }

    fn resolve_hash(
        &self,
        _hash: FileHash,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::ResolveHash)) })
    }

    fn dependents(
        &self,
        _project: ProjectId,
        _page: PageRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependents)) })
    }

    fn download_metadata(
        &self,
        _file: FileId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, File> {
        Box::pin(async { Err(SourceError::NotFound) })
    }
}

fn create_fabric_profile(name: &str) -> CreateProfileInput {
    CreateProfileInput {
        name: name.into(),
        description: String::new(),
        icon: None,
        game_version: "1.21.1".into(),
        loader: ProfileLoader::Fabric,
        loader_version: Some("0.16.4".into()),
        java_selection: None,
        jvm_memory_mb: None,
        jvm_args: vec![],
        resolution: None,
        account_ref: None,
    }
}

fn test_download_config(max_cache_bytes: u64) -> DownloadConfig {
    DownloadConfig {
        max_concurrent_artifacts: 3,
        max_concurrent_icons: 2,
        max_queue_items: 64,
        max_artifact_bytes: 32 * 1024 * 1024,
        max_cache_bytes,
        min_free_disk_margin: 1024,
        request_timeout: Duration::from_secs(5),
        progress_event_interval: Duration::from_millis(25),
        progress_persist_interval: Duration::from_millis(25),
        progress_persist_bytes: 16 * 1024,
        url_policy: UrlPolicy {
            allow_loopback_http: true,
            extra_allowed_hosts: vec!["127.0.0.1".into()],
            max_redirects: 3,
        },
        retry_policy: RetryPolicy {
            max_retries: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
            max_retry_after: Duration::from_secs(1),
        },
    }
}

fn test_install_config() -> InstallConfig {
    InstallConfig {
        min_free_disk_margin: 1024,
        lockfile_reserve_bytes: 4096,
        unknown_artifact_estimate_bytes: 64 * 1024,
        archive_limits: ArchiveSafetyLimits::default(),
    }
}

async fn setup_stack(
    root: &std::path::Path,
    max_cache_bytes: u64,
    disk: Arc<dyn DiskSpaceChecker>,
    faults: Option<Arc<dyn FaultInjector>>,
) -> (Storage, JobManager, DownloadManager, InstallEngine) {
    let paths = AppPaths::from_root(root).unwrap();
    let storage = Storage::open(&paths).await.unwrap();
    let jobs = JobManager::new();
    let dm = DownloadManager::with_config(
        storage.clone(),
        jobs.clone(),
        test_download_config(max_cache_bytes),
        Arc::clone(&disk),
    )
    .unwrap();
    let engine = match faults {
        Some(fi) => InstallEngine::with_test_faults(
            storage.clone(),
            dm.clone(),
            jobs.clone(),
            test_install_config(),
            disk,
            Arc::new(DefaultRuntimeGameGuard),
            fi,
        )
        .unwrap(),
        None => InstallEngine::with_dependencies(
            storage.clone(),
            dm.clone(),
            jobs.clone(),
            test_install_config(),
            disk,
            Arc::new(DefaultRuntimeGameGuard),
        )
        .unwrap(),
    };
    (storage, jobs, dm, engine)
}

fn run_async(fut: impl std::future::Future<Output = ()>) {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(20), fut)
            .await
            .expect("install engine test timed out");
    });
}

async fn plan_profile(
    storage: &Storage,
    profile_id: Uuid,
    providers: Vec<Arc<dyn ContentProvider>>,
    roots: Vec<PreviewSelectionInput>,
    removals: Vec<crate::preview::RemovalRequestInput>,
    confirmations: Vec<crate::preview::ConfirmationTokenDto>,
    datapack_world: Option<String>,
) -> (InstallPlan, BTreeMap<ProjectId, ContentKind>) {
    plan_profile_with_revision(
        storage,
        Uuid::new_v4(),
        profile_id,
        providers,
        roots,
        removals,
        confirmations,
        datapack_world,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn plan_profile_with_revision(
    storage: &Storage,
    revision: Uuid,
    profile_id: Uuid,
    providers: Vec<Arc<dyn ContentProvider>>,
    roots: Vec<PreviewSelectionInput>,
    removals: Vec<crate::preview::RemovalRequestInput>,
    confirmations: Vec<crate::preview::ConfirmationTokenDto>,
    datapack_world: Option<String>,
) -> (InstallPlan, BTreeMap<ProjectId, ContentKind>) {
    let req = PreviewRequest {
        revision,
        profile_id: Some(profile_id),
        game_version: "1.21.1".into(),
        loader: Loader::Fabric,
        loader_version: Some("0.16.4".into()),
        java_version: None,
        side: Some(SideInput::Client),
        datapack_world,
        roots,
        policy: PreviewPolicyInput {
            channels: crate::preview::ChannelPolicyDto::ReleaseOnly,
            allowed_sources: None,
            preferred_source: None,
            allow_source_alternatives: false,
            replace_compatible_installed: false,
        },
        relationship_choices: Vec::new(),
        removals,
        confirmations,
    };
    let (plan, _snap, kinds, _world) = execute_profile_preview_plan(
        req,
        &providers,
        &[],
        Some(storage),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    (plan, kinds)
}

fn selection_input(
    project: &str,
    version: &str,
    filename: &str,
    kind: ContentKind,
) -> PreviewSelectionInput {
    PreviewSelectionInput {
        project: mr_project(project),
        version: mr_version(version),
        file: Some(mr_file_id(version, filename)),
        kind: Some(kind),
    }
}

fn exec_request(
    profile_id: Uuid,
    plan: InstallPlan,
    project_kinds: BTreeMap<ProjectId, ContentKind>,
    datapack_world: Option<String>,
) -> ExecuteInstallRequest {
    ExecuteInstallRequest {
        profile_id,
        plan,
        context: InstallPlanContext {
            project_kinds,
            datapack_world,
            ..Default::default()
        },
    }
}

// ---------------------------------------------------------------------------
// 1. Single File + Dependencies & Final Consistency
// ---------------------------------------------------------------------------

#[test]
fn install_single_file_and_dependencies_commits_fs_lockfile_and_sqlite_consistently() {
    let mod_a = make_fabric_jar("mod-a", "Mod A", "1.0.0");
    let mod_b = make_fabric_jar("mod-b", "Mod B", "1.0.0");
    let mod_c = make_fabric_jar("mod-c", "Mod C", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/a.jar".into(), mod_a.clone()),
        ("/b.jar".into(), mod_b.clone()),
        ("/c.jar".into(), mod_c.clone()),
    ]));

    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-a",
            "ver-a1",
            "1.0.0",
            vec![mr_file(
                "ver-a1",
                "mod-a-1.0.0.jar",
                &mod_a,
                server.url("/a.jar"),
            )],
            vec![Dependency {
                origin: mr_version("ver-a1"),
                origin_file: None,
                target_project: Some(mr_project("proj-b")),
                target_version: Some(mr_version("ver-b1")),
                kind: DependencyKind::Required,
                filename: None,
                constraint: None,
                provenance: Provenance::default(),
            }],
        ),
        mr_version_details(
            "proj-b",
            "ver-b1",
            "1.0.0",
            vec![mr_file(
                "ver-b1",
                "mod-b-1.0.0.jar",
                &mod_b,
                server.url("/b.jar"),
            )],
            vec![Dependency {
                origin: mr_version("ver-b1"),
                origin_file: None,
                target_project: Some(mr_project("proj-c")),
                target_version: Some(mr_version("ver-c1")),
                kind: DependencyKind::Required,
                filename: None,
                constraint: None,
                provenance: Provenance::default(),
            }],
        ),
        mr_version_details(
            "proj-c",
            "ver-c1",
            "1.0.0",
            vec![mr_file(
                "ver-c1",
                "mod-c-1.0.0.jar",
                &mod_c,
                server.url("/c.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Chain Profile"))
            .await
            .unwrap();
        let initial_rev = profile.revision;
        let mut events = engine.subscribe();

        let (plan, mut kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider],
            vec![selection_input(
                "proj-a",
                "ver-a1",
                "mod-a-1.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        kinds.insert(mr_project("proj-b"), ContentKind::Mod);
        kinds.insert(mr_project("proj-c"), ContentKind::Mod);
        assert_ne!(plan.status(), PlanStatus::Blocked);

        let view = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan, kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(view.state, InstallTransactionState::Completed);
        assert_eq!(view.commit_stage, CommitStage::Finalized);
        assert_eq!(view.counts.install, 3);
        assert_eq!(view.integrity_summary.verified_expected_hash, 3);
        assert_eq!(view.integrity_summary.local_fingerprint_only, 0);

        // Verify Adaptive Spatial UI phase progression events.
        let mut seen_phases = Vec::new();
        while let Ok(ev) = events.try_recv() {
            seen_phases.push(ev.transaction.phase);
        }
        assert!(seen_phases.contains(&InstallPhase::Preparing));
        assert!(seen_phases.contains(&InstallPhase::Downloading));
        assert!(seen_phases.contains(&InstallPhase::Verifying));
        assert!(seen_phases.contains(&InstallPhase::Installing));
        assert!(seen_phases.contains(&InstallPhase::Committing));
        assert_eq!(seen_phases.last().copied(), Some(InstallPhase::Completed));

        // Verify files in game/mods/.
        let game_dir = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game");
        assert_eq!(
            std::fs::read(game_dir.join("mods/mod-a-1.0.0.jar")).unwrap(),
            mod_a
        );
        assert_eq!(
            std::fs::read(game_dir.join("mods/mod-b-1.0.0.jar")).unwrap(),
            mod_b
        );
        assert_eq!(
            std::fs::read(game_dir.join("mods/mod-c-1.0.0.jar")).unwrap(),
            mod_c
        );

        // Verify SQLite profile state & rotated revision.
        let updated = storage.profiles().get(profile.id.as_uuid()).await.unwrap();
        assert_eq!(updated.state, ProfileState::Ready);
        assert_ne!(updated.revision, initial_rev);
        assert_eq!(updated.revision, view.target_revision);

        // Verify lockfile consistency & absence of forbidden provider metadata.
        let raw_lf = std::fs::read_to_string(
            storage
                .paths()
                .profiles_root()
                .join(profile.id.as_hyphenated())
                .join("lockfile.json"),
        )
        .unwrap();
        assert!(!raw_lf.contains("must_never_reach_sqlite_or_lockfile"));
        let LockfileLoadOutcome::Valid(lockfile) = parse_lockfile_str(&raw_lf, profile.id) else {
            panic!("expected valid lockfile");
        };
        assert_eq!(lockfile.profile_revision, updated.revision);
        assert_eq!(lockfile.entries.len(), 3);

        // Verify SQLite journal persisted without secrets/forbidden metadata and backup dir cleaned up.
        let tx_rec = storage
            .install()
            .get_transaction(view.transaction_id)
            .await
            .unwrap();
        assert_eq!(tx_rec.state, InstallTransactionState::Completed);
        assert_eq!(tx_rec.commit_stage, CommitStage::Finalized);
        assert!(tx_rec.lockfile_committed);
        assert!(tx_rec.sqlite_committed);
        let ops = storage
            .install()
            .list_ops(view.transaction_id)
            .await
            .unwrap();
        assert_eq!(ops.len(), 3);
        for op in &ops {
            assert_eq!(op.op_state, modhub::install::InstallOpState::Applied);
            assert_eq!(
                op.integrity_level,
                Some(IntegrityLevel::VerifiedExpectedHash)
            );
            let prov_json = serde_json::to_string(&op.target_provenance).unwrap();
            assert!(!prov_json.contains("must_never_reach_sqlite_or_lockfile"));
        }
        assert!(
            !storage
                .paths()
                .install_tx_dirs_exist(profile.id, view.transaction_id)
                .unwrap()
        );

        // Subsequent ProfileSnapshotService scan sees all 3 as Managed.
        let snap = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(snap.snapshot.counts.managed, 3);
        assert!(snap.snapshot.complete);

        // Cache pins released cleanly.
        assert_eq!(
            storage
                .downloads()
                .find_cache_candidate(Some(&sha256_hex(&mod_a)), None, None)
                .await
                .unwrap()
                .unwrap()
                .pin_count,
            0
        );

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 2. Shared Dependency Without Duplication
// ---------------------------------------------------------------------------

#[test]
fn install_shared_dependency_without_duplication() {
    let mod_a = make_fabric_jar("mod-a", "Mod A", "1.0.0");
    let mod_b = make_fabric_jar("mod-b", "Mod B", "1.0.0");
    let shared = make_fabric_jar("shared-lib", "Shared", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/a.jar".into(), mod_a.clone()),
        ("/b.jar".into(), mod_b.clone()),
        ("/shared.jar".into(), shared.clone()),
    ]));

    let shared_dep = Dependency {
        origin: mr_version("ver-a1"),
        origin_file: None,
        target_project: Some(mr_project("proj-shared")),
        target_version: Some(mr_version("ver-s1")),
        kind: DependencyKind::Required,
        filename: None,
        constraint: None,
        provenance: Provenance::default(),
    };
    let shared_dep_b = Dependency {
        origin: mr_version("ver-b1"),
        origin_file: None,
        ..shared_dep.clone()
    };
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-a",
            "ver-a1",
            "1.0.0",
            vec![mr_file("ver-a1", "a.jar", &mod_a, server.url("/a.jar"))],
            vec![shared_dep],
        ),
        mr_version_details(
            "proj-b",
            "ver-b1",
            "1.0.0",
            vec![mr_file("ver-b1", "b.jar", &mod_b, server.url("/b.jar"))],
            vec![shared_dep_b],
        ),
        mr_version_details(
            "proj-shared",
            "ver-s1",
            "1.0.0",
            vec![mr_file(
                "ver-s1",
                "shared.jar",
                &shared,
                server.url("/shared.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Shared Dep"))
            .await
            .unwrap();

        let (plan, mut kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider],
            vec![
                selection_input("proj-a", "ver-a1", "a.jar", ContentKind::Mod),
                selection_input("proj-b", "ver-b1", "b.jar", ContentKind::Mod),
            ],
            vec![],
            vec![],
            None,
        )
        .await;
        kinds.insert(mr_project("proj-shared"), ContentKind::Mod);

        let view = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan, kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(view.counts.install, 3);
        assert_eq!(server.request_count(), 3);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 3. Keep, Upgrade, Downgrade, Replace, Remove
// ---------------------------------------------------------------------------

#[test]
fn keep_upgrade_downgrade_replace_and_remove_work_end_to_end() {
    let lib_v1 = make_fabric_jar("lib-keep", "Lib Keep", "1.0.0");
    let mod_v1 = make_fabric_jar("mod-u", "Mod U", "1.0.0");
    let mod_v2 = make_fabric_jar("mod-u", "Mod U", "2.0.0");
    let rep_new = make_fabric_jar("mod-rep", "Mod Rep", "2.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/lib-1.jar".into(), lib_v1.clone()),
        ("/mod-u-1.jar".into(), mod_v1.clone()),
        ("/mod-u-2.jar".into(), mod_v2.clone()),
        ("/rep-2.jar".into(), rep_new.clone()),
    ]));

    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-lib",
            "ver-lib1",
            "1.0.0",
            vec![mr_file(
                "ver-lib1",
                "lib-keep-1.0.0.jar",
                &lib_v1,
                server.url("/lib-1.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-u",
            "ver-u1",
            "1.0.0",
            vec![mr_file(
                "ver-u1",
                "mod-u-1.0.0.jar",
                &mod_v1,
                server.url("/mod-u-1.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-u",
            "ver-u2",
            "2.0.0",
            vec![mr_file(
                "ver-u2",
                "mod-u-2.0.0.jar",
                &mod_v2,
                server.url("/mod-u-2.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-rep",
            "ver-r2",
            "2.0.0",
            vec![mr_file(
                "ver-r2",
                "mod-rep-2.0.0.jar",
                &rep_new,
                server.url("/rep-2.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Lifecycle Ops"))
            .await
            .unwrap();

        // Step 1: Install lib-keep + mod-u 1.0.0
        let (plan1, kinds1) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![
                selection_input(
                    "proj-lib",
                    "ver-lib1",
                    "lib-keep-1.0.0.jar",
                    ContentKind::Mod,
                ),
                selection_input("proj-u", "ver-u1", "mod-u-1.0.0.jar", ContentKind::Mod),
            ],
            vec![],
            vec![],
            None,
        )
        .await;
        engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan1, kinds1, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let lib_path = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game/mods/lib-keep-1.0.0.jar");
        let lib_mtime_before = std::fs::metadata(&lib_path).unwrap().modified().unwrap();

        // Step 2: Keep lib-keep, Upgrade mod-u 1.0.0 -> 2.0.0, Install mod-rep 2.0.0
        let (plan2, kinds2) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![
                selection_input(
                    "proj-lib",
                    "ver-lib1",
                    "lib-keep-1.0.0.jar",
                    ContentKind::Mod,
                ),
                selection_input("proj-u", "ver-u2", "mod-u-2.0.0.jar", ContentKind::Mod),
                selection_input("proj-rep", "ver-r2", "mod-rep-2.0.0.jar", ContentKind::Mod),
            ],
            vec![],
            vec![],
            None,
        )
        .await;
        let view2 = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan2, kinds2, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(view2.counts.keep, 1);
        assert_eq!(view2.counts.upgrade, 1);
        assert_eq!(view2.counts.install, 1);
        assert_eq!(
            std::fs::metadata(&lib_path).unwrap().modified().unwrap(),
            lib_mtime_before
        );
        let mods_dir = lib_path.parent().unwrap();
        assert!(!mods_dir.join("mod-u-1.0.0.jar").exists());
        assert!(mods_dir.join("mod-u-2.0.0.jar").exists());

        // Step 3: Downgrade mod-u 2.0.0 -> 1.0.0 and Remove mod-rep
        let snap = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        let rep_key = snap
            .snapshot
            .entries
            .iter()
            .find(|e| e.filename == "mod-rep-2.0.0.jar")
            .unwrap()
            .key
            .clone();

        let (plan3, kinds3) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![
                selection_input(
                    "proj-lib",
                    "ver-lib1",
                    "lib-keep-1.0.0.jar",
                    ContentKind::Mod,
                ),
                selection_input("proj-u", "ver-u1", "mod-u-1.0.0.jar", ContentKind::Mod),
            ],
            vec![crate::preview::RemovalRequestInput::ByKey { key: rep_key }],
            vec![],
            None,
        )
        .await;
        let req3 = ExecuteInstallRequest {
            profile_id: profile.id.as_uuid(),
            plan: plan3,
            context: InstallPlanContext {
                project_kinds: kinds3,
                removals: vec![RemovalRequest::ByKey(
                    snap.snapshot
                        .entries
                        .iter()
                        .find(|e| e.filename == "mod-rep-2.0.0.jar")
                        .unwrap()
                        .key
                        .clone(),
                )],
                ..Default::default()
            },
        };
        let view3 = engine
            .execute_plan(req3, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(view3.counts.keep, 1);
        assert_eq!(view3.counts.downgrade, 1);
        assert_eq!(view3.counts.remove, 1);
        assert!(mods_dir.join("mod-u-1.0.0.jar").exists());
        assert!(!mods_dir.join("mod-u-2.0.0.jar").exists());
        assert!(!mods_dir.join("mod-rep-2.0.0.jar").exists());

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 4. Protected Files, Collisions, Stale Plans & Confirmations
// ---------------------------------------------------------------------------

#[test]
fn protects_pinned_manual_untracked_files_and_rejects_collisions_and_stale_plans() {
    let mod_v1 = make_fabric_jar("mod-p", "Mod P", "1.0.0");
    let mod_v2 = make_fabric_jar("mod-p", "Mod P", "2.0.0");
    let collision_jar = make_fabric_jar("user-mod", "User Mod", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/p1.jar".into(), mod_v1.clone()),
        ("/p2.jar".into(), mod_v2.clone()),
        ("/user.jar".into(), collision_jar.clone()),
    ]));

    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-p",
            "ver-p1",
            "1.0.0",
            vec![mr_file(
                "ver-p1",
                "mod-p-1.0.0.jar",
                &mod_v1,
                server.url("/p1.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-p",
            "ver-p2",
            "2.0.0",
            vec![mr_file(
                "ver-p2",
                "mod-p-2.0.0.jar",
                &mod_v2,
                server.url("/p2.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-user",
            "ver-u1",
            "1.0.0",
            vec![mr_file(
                "ver-u1",
                "UserMod.jar",
                &collision_jar,
                server.url("/user.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Protected Profile"))
            .await
            .unwrap();

        // Install mod-p 1.0.0 then pin it in lockfile as PinMode::Version and also drop an untracked usermod.jar
        let (plan1, kinds1) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-p",
                "ver-p1",
                "mod-p-1.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let view1 = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan1, kinds1, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let prof_root = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated());
        let lf_path = prof_root.join("lockfile.json");
        let LockfileLoadOutcome::Valid(mut lf) =
            parse_lockfile_str(&std::fs::read_to_string(&lf_path).unwrap(), profile.id)
        else {
            panic!();
        };
        lf.entries[0].pin = PinMode::Version;
        std::fs::write(&lf_path, serde_json::to_string_pretty(&lf).unwrap()).unwrap();

        // Write an untracked lowercase `usermod.jar` (case collision with `UserMod.jar`)
        let untracked_path = prof_root.join("game/mods/usermod.jar");
        std::fs::write(&untracked_path, b"user-bytes-do-not-overwrite").unwrap();

        // 1) Unconfirmed upgrade of pinned mod-p is Blocked -> rejected!
        let (blocked_plan, blocked_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-p",
                "ver-p2",
                "mod-p-2.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        assert_eq!(blocked_plan.status(), PlanStatus::Blocked);
        let err = engine
            .execute_plan(
                exec_request(
                    profile.id.as_uuid(),
                    blocked_plan.clone(),
                    blocked_kinds,
                    None,
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&err), ErrorCode::PlanStale);
        assert!(prof_root.join("game/mods/mod-p-1.0.0.jar").exists());

        // 2) Confirmed upgrade of pinned mod-p succeeds, and untracked file stays untouched!
        let req_tokens: Vec<_> = blocked_plan
            .confirmation_requirements()
            .iter()
            .map(|r| crate::preview::ConfirmationTokenDto::from(&r.token))
            .collect();
        let req_confs: Vec<_> = blocked_plan
            .confirmation_requirements()
            .iter()
            .map(|r| r.token.confirm())
            .collect();
        assert_eq!(req_tokens.len(), 1);
        let (confirmed_plan, confirmed_kinds) = plan_profile_with_revision(
            &storage,
            blocked_plan.revision(),
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-p",
                "ver-p2",
                "mod-p-2.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            req_tokens,
            None,
        )
        .await;
        assert_ne!(confirmed_plan.status(), PlanStatus::Blocked);
        assert!(confirmed_plan.confirmation_requirements().is_empty());
        assert!(confirmed_plan.rejected_confirmations().is_empty());

        // First test stale plan: pass old revision context (no confirmations or mismatched revision) -> rejected!
        let stale_err = engine
            .execute_plan(
                exec_request(
                    profile.id.as_uuid(),
                    confirmed_plan.clone(),
                    confirmed_kinds.clone(),
                    None,
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&stale_err), ErrorCode::PlanStale);

        // Now pass matching confirmations -> succeeds!
        let ok_req = ExecuteInstallRequest {
            profile_id: profile.id.as_uuid(),
            plan: confirmed_plan.clone(),
            context: InstallPlanContext {
                project_kinds: confirmed_kinds.clone(),
                confirmations: req_confs.clone(),
                expected_profile_revision: Some(view1.target_revision),
                ..Default::default()
            },
        };
        engine
            .execute_plan(ok_req, CancellationToken::new())
            .await
            .unwrap();
        assert!(prof_root.join("game/mods/mod-p-2.0.0.jar").exists());
        assert_eq!(
            std::fs::read(&untracked_path).unwrap(),
            b"user-bytes-do-not-overwrite"
        );

        // Re-running the old `confirmed_plan` now fails as stale (profile revision changed).
        let replay_err = engine
            .execute_plan(
                ExecuteInstallRequest {
                    profile_id: profile.id.as_uuid(),
                    plan: confirmed_plan,
                    context: InstallPlanContext {
                        project_kinds: confirmed_kinds,
                        confirmations: req_confs,
                        ..Default::default()
                    },
                },
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error_code_of(&replay_err),
            ErrorCode::ProfileRevisionMismatch
        );

        // 3) Filename collision (case-insensitive) with existing untracked `usermod.jar` is rejected!
        let (col_plan, col_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-user",
                "ver-u1",
                "UserMod.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let col_err = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), col_plan, col_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&col_err), ErrorCode::InstallConflict);
        assert_eq!(
            std::fs::read(&untracked_path).unwrap(),
            b"user-bytes-do-not-overwrite"
        );

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 5. Profile Changed During Download, Missing/Corrupt Artifact, Cache Pinning
// ---------------------------------------------------------------------------

#[test]
fn detects_profile_change_during_download_and_holds_cache_pin_against_eviction() {
    let mod_a = make_fabric_jar("mod-slow", "Slow Mod", "1.0.0");
    let mod_old = make_fabric_jar("mod-old", "Old Mod", "1.0.0");
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(Some(gate_rx)));
    let started_dl = Arc::new(Notify::new());
    let started_dl_srv = Arc::clone(&started_dl);

    let mod_a_srv = mod_a.clone();
    let server = LocalHttpServer::start_handler(Arc::new(move |path, stream| {
        if path == "/slow.jar" {
            started_dl_srv.notify_one();
            if let Some(rx) = gate_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                mod_a_srv.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&mod_a_srv);
        } else {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                mod_old.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&mod_old);
        }
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Write);
    }));

    let provider: Arc<dyn ContentProvider> =
        Arc::new(StubProvider::modrinth(vec![mr_version_details(
            "proj-slow",
            "ver-s1",
            "1.0.0",
            vec![mr_file(
                "ver-s1",
                "slow.jar",
                &mod_a,
                server.url("/slow.jar"),
            )],
            vec![],
        )]));

    // Test A: Profile modified on disk while downloading -> post-download check aborts before apply!
    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Concurrent Mutate"))
            .await
            .unwrap();
        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-slow",
                "ver-s1",
                "slow.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;

        let engine_c = engine.clone();
        let storage_c = storage.clone();
        let pid = profile.id;
        let waiter = started_dl.notified();
        let handle = tauri::async_runtime::spawn(async move {
            engine_c
                .execute_plan(
                    exec_request(pid.as_uuid(), plan, kinds, None),
                    CancellationToken::new(),
                )
                .await
        });

        waiter.await;
        // Inject an untracked file into `game/mods/` while download is in progress!
        std::fs::write(
            storage_c
                .paths()
                .profiles_root()
                .join(pid.as_hyphenated())
                .join("game/mods/sneaky.jar"),
            b"external-change",
        )
        .unwrap();
        let _ = gate_tx.send(());

        let res = handle.await.unwrap();
        assert!(res.is_err());
        assert!(
            !storage
                .paths()
                .profiles_root()
                .join(pid.as_hyphenated())
                .join("game/mods/slow.jar")
                .exists()
        );

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // Test B: Cache LRU eviction during transaction does NOT evict pinned artifact!
    let mod_keep_pin = make_fabric_jar("mod-pin", "Pin", "1.0.0");
    let server2 =
        LocalHttpServer::start_routes(BTreeMap::from([("/pin.jar".into(), mod_keep_pin.clone())]));
    let provider2: Arc<dyn ContentProvider> =
        Arc::new(StubProvider::modrinth(vec![mr_version_details(
            "proj-pin",
            "ver-pin1",
            "1.0.0",
            vec![mr_file(
                "ver-pin1",
                "pin.jar",
                &mod_keep_pin,
                server2.url("/pin.jar"),
            )],
            vec![],
        )]));
    let root2 = tempfile::tempdir().unwrap();
    run_async(async {
        let entered = Arc::new(Notify::new());
        let (pause_tx, pause_rx) = std::sync::mpsc::channel();
        let faults = TriggeredFaultInjector::pause_at(
            FaultPoint::AfterDownload,
            Arc::clone(&entered),
            pause_rx,
        );
        // Tiny max_cache_bytes = 1 byte so evict_cache_if_needed tries to evict everything unpinned!
        let (storage, jobs, dm, engine) = setup_stack(
            root2.path(),
            1,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(faults),
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Pin Cache"))
            .await
            .unwrap();
        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider2],
            vec![selection_input(
                "proj-pin",
                "ver-pin1",
                "pin.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;

        let engine_c = engine.clone();
        let notified = entered.notified();
        let handle = tauri::async_runtime::spawn(async move {
            engine_c
                .execute_plan(
                    exec_request(profile.id.as_uuid(), plan, kinds, None),
                    CancellationToken::new(),
                )
                .await
        });

        notified.await;
        // Trigger LRU eviction right in the middle of the transaction (AfterDownload)!
        let evicted = dm.evict_cache_if_needed().await.unwrap();
        assert_eq!(
            evicted, 0,
            "pinned artifact must NOT be evicted mid-transaction"
        );
        let _ = pause_tx.send(());

        let view = handle.await.unwrap().unwrap();
        assert_eq!(view.state, InstallTransactionState::Completed);

        // Now after completion, pin_count returned to 0 -> eviction succeeds!
        let evicted_after = dm.evict_cache_if_needed().await.unwrap();
        assert_eq!(evicted_after, 1);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn rejects_corrupt_download_and_manual_restricted_actions_and_disk_full() {
    let mod_bytes = make_fabric_jar("mod-hash", "Hash", "1.0.0");
    let bad_bytes = b"corrupted-payload-not-matching-sha512".to_vec();
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/bad.jar".into(), bad_bytes),
        ("/ok.jar".into(), mod_bytes.clone()),
    ]));

    // 1) Corrupt payload triggers HASH_MISMATCH
    let bad_file = File {
        id: mr_file_id("ver-bad", "bad.jar"),
        filename: "bad.jar".into(),
        size_bytes: Some(mod_bytes.len() as u64),
        hashes: Some(hashes_for_file(&mod_bytes)),
        primary: Some(true),
        download: DownloadAccess::Direct {
            url: server.url("/bad.jar"),
        },
        provenance: Provenance::default(),
    };
    let bad_provider: Arc<dyn ContentProvider> =
        Arc::new(StubProvider::modrinth(vec![mr_version_details(
            "proj-bad",
            "ver-bad",
            "1.0.0",
            vec![bad_file],
            vec![],
        )]));

    // 2) Manual CurseForge route blocked from automatic download
    let manual_file = File {
        id: cf_file_id(42, "manual.jar"),
        filename: "manual.jar".into(),
        size_bytes: Some(1024),
        hashes: None,
        primary: Some(true),
        download: DownloadAccess::Manual {
            official_url: "https://www.curseforge.com/minecraft/mc-mods/demo".into(),
        },
        provenance: Provenance::default(),
    };
    let manual_provider: Arc<dyn ContentProvider> =
        Arc::new(StubProvider::curseforge(vec![VersionDetails {
            version: Version {
                id: cf_version(42),
                project: cf_project(10),
                name: Some("1.0".into()),
                version_number: Some("1.0.0".into()),
                game_versions: Some(vec![GameVersion(
                    ExternalKey::try_from("1.21.1".to_owned()).unwrap(),
                )]),
                loaders: Some(vec![Loader::Fabric]),
                channel: Some(ReleaseChannel::Release),
                published_at_unix_ms: Some(1_700_000_000_000),
                provenance: Provenance::default(),
            },
            files: vec![manual_file],
            dependencies: vec![],
        }]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let disk = Arc::new(FixedDiskSpace(Arc::new(AtomicU64::new(512 * 1024 * 1024))));
        let (storage, jobs, dm, engine) =
            setup_stack(root.path(), 64 * 1024 * 1024, disk.clone(), None).await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Guard Checks"))
            .await
            .unwrap();

        let (bad_plan, bad_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![bad_provider],
            vec![selection_input(
                "proj-bad",
                "ver-bad",
                "bad.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let err = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), bad_plan, bad_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&err), ErrorCode::HashMismatch);

        // Manual CurseForge file blocked
        let (manual_plan, mut manual_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![manual_provider],
            vec![PreviewSelectionInput {
                project: cf_project(10),
                version: cf_version(42),
                file: Some(cf_file_id(42, "manual.jar")),
                kind: Some(ContentKind::Mod),
            }],
            vec![],
            vec![],
            None,
        )
        .await;
        manual_kinds.insert(cf_project(10), ContentKind::Mod);
        let manual_err = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), manual_plan, manual_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&manual_err), ErrorCode::FileRestricted);

        // Insufficient disk space preserves profile
        let ok_provider: Arc<dyn ContentProvider> =
            Arc::new(StubProvider::modrinth(vec![mr_version_details(
                "proj-ok",
                "ver-ok",
                "1.0.0",
                vec![mr_file(
                    "ver-ok",
                    "ok.jar",
                    &mod_bytes,
                    server.url("/ok.jar"),
                )],
                vec![],
            )]));
        let (ok_plan, ok_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![ok_provider],
            vec![selection_input(
                "proj-ok",
                "ver-ok",
                "ok.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        disk.0.store(128, Ordering::Release);
        let disk_err = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), ok_plan, ok_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&disk_err), ErrorCode::DiskFull);
        assert_eq!(
            storage
                .profiles()
                .get(profile.id.as_uuid())
                .await
                .unwrap()
                .state,
            ProfileState::Draft
        );

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 6. Fault Injection: Backup, Apply, Lockfile Write, SQLite Commit
// ---------------------------------------------------------------------------

#[test]
fn fault_injection_handles_backup_apply_lockfile_and_sqlite_failures() {
    let mod_v1 = make_fabric_jar("mod-f", "Mod F", "1.0.0");
    let mod_v2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_extra = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/f1.jar".into(), mod_v1.clone()),
        ("/f2.jar".into(), mod_v2.clone()),
        ("/e1.jar".into(), mod_extra.clone()),
    ]));
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f1",
            "1.0.0",
            vec![mr_file(
                "ver-f1",
                "mod-f-1.0.0.jar",
                &mod_v1,
                server.url("/f1.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-f",
            "ver-f2",
            "2.0.0",
            vec![mr_file(
                "ver-f2",
                "mod-f-2.0.0.jar",
                &mod_v2,
                server.url("/f2.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-e",
            "ver-e1",
            "1.0.0",
            vec![mr_file(
                "ver-e1",
                "mod-e-1.0.0.jar",
                &mod_extra,
                server.url("/e1.jar"),
            )],
            vec![],
        ),
    ]));

    for fault_point in [
        FaultPoint::DuringFirstBackup,
        FaultPoint::DuringApply(1),
        FaultPoint::BeforeLockfileWrite,
        FaultPoint::BeforeSqliteCommit,
    ] {
        let root = tempfile::tempdir().unwrap();
        let prov = Arc::clone(&provider);
        let mod_v1_c = mod_v1.clone();
        let mod_v2_c = mod_v2.clone();
        run_async(async move {
            let faults = TriggeredFaultInjector::new_noop();
            let (storage, jobs, dm, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                Some(Arc::clone(&faults) as Arc<dyn FaultInjector>),
            )
            .await;
            let profile = storage
                .profiles()
                .create(create_fabric_profile("Fault Case"))
                .await
                .unwrap();

            // Seed v1 first cleanly.
            let (p1, k1) = plan_profile(
                &storage,
                profile.id.as_uuid(),
                vec![Arc::clone(&prov)],
                vec![selection_input(
                    "proj-f",
                    "ver-f1",
                    "mod-f-1.0.0.jar",
                    ContentKind::Mod,
                )],
                vec![],
                vec![],
                None,
            )
            .await;
            let v1 = engine
                .execute_plan(
                    exec_request(profile.id.as_uuid(), p1, k1, None),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            let (v1_lockfile_bytes, v1_lockfile_sha) = match storage
                .paths()
                .read_profile_lockfile_bytes(profile.id)
                .unwrap()
            {
                crate::app_paths::LockfileReadBytes::Loaded { bytes, sha256, .. } => {
                    (bytes, sha256)
                }
                other => panic!("unexpected v1 lockfile state: {other:?}"),
            };

            faults.set_fail_on(Some(fault_point));

            // Plan upgrade v1 -> v2 + install mod-e
            let (p2, k2) = plan_profile(
                &storage,
                profile.id.as_uuid(),
                vec![Arc::clone(&prov)],
                vec![
                    selection_input("proj-f", "ver-f2", "mod-f-2.0.0.jar", ContentKind::Mod),
                    selection_input("proj-e", "ver-e1", "mod-e-1.0.0.jar", ContentKind::Mod),
                ],
                vec![],
                vec![],
                None,
            )
            .await;
            let err = engine
                .execute_plan(
                    exec_request(profile.id.as_uuid(), p2, k2, None),
                    CancellationToken::new(),
                )
                .await
                .unwrap_err();
            assert_eq!(error_code_of(&err), ErrorCode::InstallStorageFailed);
            faults.set_fail_on(None);

            let mods_dir = storage
                .paths()
                .profiles_root()
                .join(profile.id.as_hyphenated())
                .join("game/mods");
            let after_profile = storage.profiles().get(profile.id.as_uuid()).await.unwrap();

            match fault_point {
                FaultPoint::DuringFirstBackup
                | FaultPoint::DuringApply(_)
                | FaultPoint::BeforeLockfileWrite => {
                    // Clean rollback: v1 restored byte-for-byte, v2/mod-e absent, profile Ready at v1.target_revision!
                    assert_eq!(after_profile.state, ProfileState::Ready);
                    assert_eq!(after_profile.revision, v1.target_revision);
                    assert_eq!(
                        std::fs::read(mods_dir.join("mod-f-1.0.0.jar")).unwrap(),
                        mod_v1_c
                    );
                    assert!(!mods_dir.join("mod-f-2.0.0.jar").exists());
                    assert!(!mods_dir.join("mod-e-1.0.0.jar").exists());
                    match storage
                        .paths()
                        .read_profile_lockfile_bytes(profile.id)
                        .unwrap()
                    {
                        crate::app_paths::LockfileReadBytes::Loaded { bytes, sha256, .. } => {
                            assert_eq!(bytes, v1_lockfile_bytes);
                            assert_eq!(sha256, v1_lockfile_sha);
                        }
                        other => panic!("unexpected rolled-back lockfile state: {other:?}"),
                    }
                }
                FaultPoint::BeforeSqliteCommit => {
                    // SQLite commit failed after lockfile+FS -> profile marked `needs_repair`,
                    // journal + backups preserved, further installs blocked with PROFILE_NEEDS_REPAIR!
                    assert_eq!(after_profile.state, ProfileState::NeedsRepair);
                    assert_eq!(
                        std::fs::read(mods_dir.join("mod-f-2.0.0.jar")).unwrap(),
                        mod_v2_c
                    );
                    let incomplete = storage
                        .install()
                        .list_incomplete_transactions()
                        .await
                        .unwrap();
                    assert_eq!(incomplete.len(), 1);
                    assert_eq!(incomplete[0].state, InstallTransactionState::NeedsRepair);
                    assert_eq!(incomplete[0].commit_stage, CommitStage::LockfileCommitted);
                    assert!(
                        storage
                            .paths()
                            .install_tx_dirs_exist(profile.id, incomplete[0].id)
                            .unwrap()
                    );
                    let (p3, k3) = plan_profile(
                        &storage,
                        profile.id.as_uuid(),
                        vec![Arc::clone(&prov)],
                        vec![selection_input(
                            "proj-e",
                            "ver-e1",
                            "mod-e-1.0.0.jar",
                            ContentKind::Mod,
                        )],
                        vec![],
                        vec![],
                        None,
                    )
                    .await;
                    let blocked = engine
                        .execute_plan(
                            exec_request(profile.id.as_uuid(), p3, k3, None),
                            CancellationToken::new(),
                        )
                        .await
                        .unwrap_err();
                    assert_eq!(error_code_of(&blocked), ErrorCode::ProfileNeedsRepair);
                }
                _ => unreachable!(),
            }

            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
        });
    }
}

// ---------------------------------------------------------------------------
// 7. Cancellation Stages & Concurrency (Same vs Independent Profiles)
// ---------------------------------------------------------------------------

#[test]
fn cancellation_before_and_during_commit_and_profile_concurrency() {
    let mod_1 = make_fabric_jar("mod-c1", "C1", "1.0.0");
    let mod_2 = make_fabric_jar("mod-c2", "C2", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/c1.jar".into(), mod_1.clone()),
        ("/c2.jar".into(), mod_2.clone()),
    ]));
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-c1",
            "ver-c1",
            "1.0.0",
            vec![mr_file("ver-c1", "c1.jar", &mod_1, server.url("/c1.jar"))],
            vec![],
        ),
        mr_version_details(
            "proj-c2",
            "ver-c2",
            "1.0.0",
            vec![mr_file("ver-c2", "c2.jar", &mod_2, server.url("/c2.jar"))],
            vec![],
        ),
    ]));

    // A) Cancel during Apply -> rolls back cleanly
    let root = tempfile::tempdir().unwrap();
    let prov = Arc::clone(&provider);
    run_async(async move {
        let entered = Arc::new(Notify::new());
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        let faults = TriggeredFaultInjector::pause_at(
            FaultPoint::DuringApply(1),
            Arc::clone(&entered),
            gate_rx,
        );
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(faults),
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Cancel Apply"))
            .await
            .unwrap();
        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&prov)],
            vec![
                selection_input("proj-c1", "ver-c1", "c1.jar", ContentKind::Mod),
                selection_input("proj-c2", "ver-c2", "c2.jar", ContentKind::Mod),
            ],
            vec![],
            vec![],
            None,
        )
        .await;

        let cancel = CancellationToken::new();
        let cancel_c = cancel.clone();
        let engine_c = engine.clone();
        let waiter = entered.notified();
        let handle = tauri::async_runtime::spawn(async move {
            engine_c
                .execute_plan(
                    exec_request(profile.id.as_uuid(), plan, kinds, None),
                    cancel_c,
                )
                .await
        });
        waiter.await;
        cancel.cancel();
        let _ = gate_tx.send(());
        let err = handle.await.unwrap().unwrap_err();
        assert_eq!(error_code_of(&err), ErrorCode::ProviderCancelled);

        // Op 0 (`c1.jar`) must have been rolled back!
        let mods_dir = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game")
            .join("mods");
        assert!(!mods_dir.join("c1.jar").exists());
        assert!(!mods_dir.join("c2.jar").exists());
        assert_eq!(
            storage
                .profiles()
                .get(profile.id.as_uuid())
                .await
                .unwrap()
                .state,
            ProfileState::Draft
        );

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // B) Cancel during Committing -> completes cleanly at safe commit boundary!
    let root_commit = tempfile::tempdir().unwrap();
    let prov = Arc::clone(&provider);
    run_async(async move {
        let entered = Arc::new(Notify::new());
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        let faults = TriggeredFaultInjector::pause_at(
            FaultPoint::BeforeSqliteCommit,
            Arc::clone(&entered),
            gate_rx,
        );
        let (storage, jobs, dm, engine) = setup_stack(
            root_commit.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(faults),
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Cancel Commit"))
            .await
            .unwrap();
        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&prov)],
            vec![selection_input(
                "proj-c1",
                "ver-c1",
                "c1.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let cancel = CancellationToken::new();
        let cancel_c = cancel.clone();
        let engine_c = engine.clone();
        let waiter = entered.notified();
        let handle = tauri::async_runtime::spawn(async move {
            engine_c
                .execute_plan(
                    exec_request(profile.id.as_uuid(), plan, kinds, None),
                    cancel_c,
                )
                .await
        });
        waiter.await;
        cancel.cancel();
        let _ = gate_tx.send(());
        let view = handle.await.unwrap().unwrap();
        assert_eq!(view.state, InstallTransactionState::Completed);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // C) Same profile concurrent install blocked, independent profiles run concurrently!
    let root_conc = tempfile::tempdir().unwrap();
    let prov = Arc::clone(&provider);
    run_async(async move {
        let entered = Arc::new(Notify::new());
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        let faults = TriggeredFaultInjector::pause_at(
            FaultPoint::AfterDownload,
            Arc::clone(&entered),
            gate_rx,
        );
        let (storage, jobs, dm, engine) = setup_stack(
            root_conc.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(faults),
        )
        .await;
        let prof_a = storage
            .profiles()
            .create(create_fabric_profile("Profile A"))
            .await
            .unwrap();
        let prof_b = storage
            .profiles()
            .create(create_fabric_profile("Profile B"))
            .await
            .unwrap();

        let (plan_a1, kinds_a1) = plan_profile(
            &storage,
            prof_a.id.as_uuid(),
            vec![Arc::clone(&prov)],
            vec![selection_input(
                "proj-c1",
                "ver-c1",
                "c1.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let (plan_a2, kinds_a2) = plan_profile(
            &storage,
            prof_a.id.as_uuid(),
            vec![Arc::clone(&prov)],
            vec![selection_input(
                "proj-c2",
                "ver-c2",
                "c2.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let (plan_b, kinds_b) = plan_profile(
            &storage,
            prof_b.id.as_uuid(),
            vec![Arc::clone(&prov)],
            vec![selection_input(
                "proj-c2",
                "ver-c2",
                "c2.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;

        let engine_a = engine.clone();
        let waiter = entered.notified();
        let handle_a = tauri::async_runtime::spawn(async move {
            engine_a
                .execute_plan(
                    exec_request(prof_a.id.as_uuid(), plan_a1, kinds_a1, None),
                    CancellationToken::new(),
                )
                .await
        });
        waiter.await;

        let clone_err = storage
            .profiles()
            .clone_profile(modhub::profiles::CloneProfileInput {
                source_id: prof_a.id.as_uuid(),
                expected_revision: prof_a.revision,
                name: "Blocked during download".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&clone_err), ErrorCode::ProfileLocked);
        assert_eq!(storage.profiles().list(true).await.unwrap().len(), 2);

        // Second install on same profile A must fail with PROFILE_LOCKED!
        let lock_err = engine
            .execute_plan(
                exec_request(prof_a.id.as_uuid(), plan_a2, kinds_a2, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&lock_err), ErrorCode::ProfileLocked);

        // Concurrent install on independent profile B succeeds immediately without waiting on A!
        let view_b = engine
            .execute_plan(
                exec_request(prof_b.id.as_uuid(), plan_b, kinds_b, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(view_b.state, InstallTransactionState::Completed);

        let _ = gate_tx.send(());
        let view_a = handle_a.await.unwrap().unwrap();
        assert_eq!(view_a.state, InstallTransactionState::Completed);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

// ---------------------------------------------------------------------------
// 8. Windows Junctions, Malicious ZIPs, Content Placement & Integrity Levels
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn rejects_windows_ntfs_junction_in_game_content_dir() {
    let mod_bytes = make_fabric_jar("mod-j", "J", "1.0.0");
    let server =
        LocalHttpServer::start_routes(BTreeMap::from([("/j.jar".into(), mod_bytes.clone())]));
    let provider: Arc<dyn ContentProvider> =
        Arc::new(StubProvider::modrinth(vec![mr_version_details(
            "proj-j",
            "ver-j1",
            "1.0.0",
            vec![mr_file("ver-j1", "j.jar", &mod_bytes, server.url("/j.jar"))],
            vec![],
        )]));

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Junction Guard"))
            .await
            .unwrap();
        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider],
            vec![selection_input(
                "proj-j",
                "ver-j1",
                "j.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;

        let mods_dir = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game")
            .join("mods");
        std::fs::remove_dir_all(&mods_dir).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&mods_dir)
            .arg(outside.path())
            .status()
            .unwrap();
        assert!(status.success());

        let err = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan, kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&err), ErrorCode::PathInvalid);
        assert!(!outside.path().join("j.jar").exists());

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn rejects_malicious_zip_slip_bomb_ads_reserved_and_symlink_archives() {
    use crate::app_paths::install::{safe_extract_zip_to_staging, validate_zip_archive_if_pk};

    let dir = tempfile::tempdir().unwrap();

    // 1) Zip Slip `../../escape.txt`
    let slip_bytes = make_zip(&[("../../escape.txt", b"owned")]);
    let slip_path = dir.path().join("slip.zip");
    std::fs::write(&slip_path, &slip_bytes).unwrap();
    let mut f = std::fs::File::open(&slip_path).unwrap();
    let err = validate_zip_archive_if_pk(
        &mut f,
        slip_bytes.len() as u64,
        &ArchiveSafetyLimits::default(),
    )
    .unwrap_err();
    assert_eq!(error_code_of(&err), ErrorCode::UnsafeArchive);

    // 2) Windows reserved name & NTFS ADS
    for bad_entry in ["CON.txt", "dir/file.txt:hidden_stream", "a\\b.txt"] {
        let bytes = make_zip(&[(bad_entry, b"x")]);
        let p = dir.path().join("badname.zip");
        std::fs::write(&p, &bytes).unwrap();
        let mut f = std::fs::File::open(&p).unwrap();
        let err =
            validate_zip_archive_if_pk(&mut f, bytes.len() as u64, &ArchiveSafetyLimits::default())
                .unwrap_err();
        assert_eq!(error_code_of(&err), ErrorCode::UnsafeArchive);
    }

    // 3) Case collision inside ZIP
    let case_bytes = make_zip(&[("Assets/a.png", b"1"), ("assets/A.png", b"2")]);
    let case_path = dir.path().join("case.zip");
    std::fs::write(&case_path, &case_bytes).unwrap();
    let mut f = std::fs::File::open(&case_path).unwrap();
    let err = validate_zip_archive_if_pk(
        &mut f,
        case_bytes.len() as u64,
        &ArchiveSafetyLimits::default(),
    )
    .unwrap_err();
    assert_eq!(error_code_of(&err), ErrorCode::UnsafeArchive);

    // 4) Symlink entry inside ZIP
    let mut sym_buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut sym_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zw.add_symlink("link.txt", "/etc/passwd", opts).unwrap();
        zw.finish().unwrap();
    }
    let sym_bytes = sym_buf.into_inner();
    let sym_path = dir.path().join("sym.zip");
    std::fs::write(&sym_path, &sym_bytes).unwrap();
    let mut f = std::fs::File::open(&sym_path).unwrap();
    let err = validate_zip_archive_if_pk(
        &mut f,
        sym_bytes.len() as u64,
        &ArchiveSafetyLimits::default(),
    )
    .unwrap_err();
    assert_eq!(error_code_of(&err), ErrorCode::UnsafeArchive);

    // 5) High-compression ZIP bomb (exceeds ratio/size limit without writing outside staging)
    let mut bomb_buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut bomb_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("bomb.bin", opts).unwrap();
        let zeros = vec![0u8; 2 * 1024 * 1024];
        zw.write_all(&zeros).unwrap();
        zw.finish().unwrap();
    }
    let bomb_bytes = bomb_buf.into_inner();
    let bomb_path = dir.path().join("bomb.zip");
    std::fs::write(&bomb_path, &bomb_bytes).unwrap();
    let mut f = std::fs::File::open(&bomb_path).unwrap();
    let extract_dir = dir.path().join("staging_out");
    std::fs::create_dir(&extract_dir).unwrap();
    let tight_limits = ArchiveSafetyLimits {
        max_entry_bytes: 512 * 1024,
        ..ArchiveSafetyLimits::default()
    };
    let err =
        safe_extract_zip_to_staging(&mut f, bomb_bytes.len() as u64, &extract_dir, &tight_limits)
            .unwrap_err();
    assert_eq!(error_code_of(&err), ErrorCode::LocalLimitExceeded);
    assert_eq!(std::fs::read_dir(&extract_dir).unwrap().count(), 0);

    // 6) Multi-entry small-chunk ZIP bomb: each entry stays under `max_entry_bytes`
    // and aggregate uncompressed size stays under `max_total_bytes`, yet aggregate
    // uncompressed/compressed ratio exceeds `max_compression_ratio` without trusting header metadata.
    let mut chunk_bomb_buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut chunk_bomb_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let chunk_zeros = vec![0u8; 40 * 1024];
        for idx in 0..8 {
            zw.start_file(format!("chunk_{idx}.bin"), opts).unwrap();
            zw.write_all(&chunk_zeros).unwrap();
        }
        zw.finish().unwrap();
    }
    let chunk_bomb_bytes = chunk_bomb_buf.into_inner();
    let chunk_bomb_path = dir.path().join("chunk_bomb.zip");
    std::fs::write(&chunk_bomb_path, &chunk_bomb_bytes).unwrap();
    let mut f = std::fs::File::open(&chunk_bomb_path).unwrap();
    let ratio_limits = ArchiveSafetyLimits {
        max_entry_bytes: 128 * 1024,
        max_total_uncompressed_bytes: 512 * 1024,
        compression_ratio_threshold_bytes: 64 * 1024,
        max_compression_ratio: 10,
        ..ArchiveSafetyLimits::default()
    };
    let err = validate_zip_archive_if_pk(&mut f, chunk_bomb_bytes.len() as u64, &ratio_limits)
        .unwrap_err();
    assert_eq!(error_code_of(&err), ErrorCode::LocalLimitExceeded);
}

#[test]
fn places_all_content_types_correctly_and_distinguishes_integrity_levels() {
    let mod_bytes = make_fabric_jar("m1", "M1", "1.0.0");
    let rp_bytes = make_resource_pack_zip();
    let sp_bytes = make_shader_pack_zip();
    let dp_bytes = make_data_pack_zip();
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/m.jar".into(), mod_bytes.clone()),
        ("/rp.zip".into(), rp_bytes.clone()),
        ("/sp.zip".into(), sp_bytes.clone()),
        ("/dp.zip".into(), dp_bytes.clone()),
    ]));

    // `sp.zip` intentionally omits expected hashes -> LocalFingerprintOnly!
    let sp_no_hash = File {
        id: mr_file_id("ver-sp", "shader.zip"),
        filename: "shader.zip".into(),
        size_bytes: None, // Unknown size -> indeterminate progress without fake %
        hashes: None,
        primary: Some(true),
        download: DownloadAccess::Direct {
            url: server.url("/sp.zip"),
        },
        provenance: Provenance::default(),
    };

    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-m",
            "ver-m",
            "1.0.0",
            vec![mr_file("ver-m", "m.jar", &mod_bytes, server.url("/m.jar"))],
            vec![],
        ),
        mr_version_details(
            "proj-rp",
            "ver-rp",
            "1.0.0",
            vec![mr_file(
                "ver-rp",
                "rp.zip",
                &rp_bytes,
                server.url("/rp.zip"),
            )],
            vec![],
        ),
        mr_version_details("proj-sp", "ver-sp", "1.0.0", vec![sp_no_hash], vec![]),
        mr_version_details(
            "proj-dp",
            "ver-dp",
            "1.0.0",
            vec![mr_file(
                "ver-dp",
                "dp.zip",
                &dp_bytes,
                server.url("/dp.zip"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Content Buckets"))
            .await
            .unwrap();
        let world = storage
            .paths()
            .verify_profile_dir(profile.id)
            .unwrap()
            .game
            .join("saves/Survival");
        std::fs::create_dir(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"fixture").unwrap();
        let mut events = engine.subscribe();

        let (plan, kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider],
            vec![
                selection_input("proj-m", "ver-m", "m.jar", ContentKind::Mod),
                selection_input("proj-rp", "ver-rp", "rp.zip", ContentKind::ResourcePack),
                selection_input("proj-sp", "ver-sp", "shader.zip", ContentKind::ShaderPack),
                selection_input("proj-dp", "ver-dp", "dp.zip", ContentKind::DataPack),
            ],
            vec![],
            vec![],
            Some("Survival".into()),
        )
        .await;

        let view = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), plan, kinds, Some("Survival".into())),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(view.state, InstallTransactionState::Completed);
        assert_eq!(view.integrity_summary.verified_expected_hash, 3);
        assert_eq!(view.integrity_summary.local_fingerprint_only, 1);

        // Check no fake percent emitted during unknown-size download phase.
        while let Ok(ev) = events.try_recv() {
            if ev.transaction.phase == InstallPhase::Downloading {
                assert!(ev.transaction.progress.indeterminate);
                assert_eq!(ev.transaction.progress.percent, None);
                assert_eq!(ev.transaction.progress.total_bytes, None);
            }
        }

        let game_dir = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game");
        assert!(game_dir.join("mods/m.jar").is_file());
        assert!(game_dir.join("resourcepacks/rp.zip").is_file());
        assert!(game_dir.join("shaderpacks/shader.zip").is_file());
        assert!(game_dir.join("saves/Survival/datapacks/dp.zip").is_file());

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn replace_manual_modified_cancel_download_and_corrupt_cache_checks() {
    let mod_a1 = make_fabric_jar("mod-r", "Mod R", "1.0.0");
    let mod_a2 = make_fabric_jar("mod-r", "Mod R", "2.0.0");
    let mod_b = make_fabric_jar("mod-b", "Mod B", "1.0.0");
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(Some(gate_rx)));
    let dl_started = Arc::new(Notify::new());
    let dl_started_srv = Arc::clone(&dl_started);
    let mod_a1_c = mod_a1.clone();
    let mod_a2_c = mod_a2.clone();
    let mod_b_c = mod_b.clone();

    let server = LocalHttpServer::start_handler(Arc::new(move |path, stream| {
        let body = match path {
            "/a1.jar" => mod_a1_c.as_slice(),
            "/a2.jar" => mod_a2_c.as_slice(),
            "/b.jar" => {
                dl_started_srv.notify_one();
                if let Some(rx) = gate_rx.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
                mod_b_c.as_slice()
            }
            _ => {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.shutdown(Shutdown::Write);
                return;
            }
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Write);
    }));

    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-r",
            "ver-r1",
            "1.0.0",
            vec![mr_file(
                "ver-r1",
                "mod-r-1.0.0.jar",
                &mod_a1,
                server.url("/a1.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-r",
            "ver-r2",
            "2.0.0",
            vec![mr_file(
                "ver-r2",
                "mod-r-2.0.0.jar",
                &mod_a2,
                server.url("/a2.jar"),
            )],
            vec![],
        ),
        mr_version_details(
            "proj-b",
            "ver-b1",
            "1.0.0",
            vec![mr_file(
                "ver-b1",
                "mod-b-1.0.0.jar",
                &mod_b,
                server.url("/b.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Extra Edge Cases"))
            .await
            .unwrap();

        // 1) Install mod-r 1.0.0
        let (p1, k1) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-r",
                "ver-r1",
                "mod-r-1.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), p1, k1, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        // 2) Locally modify mod-r-1.0.0.jar on disk -> unconfirmed upgrade/replace is blocked!
        let mod_r_path = storage
            .paths()
            .profiles_root()
            .join(profile.id.as_hyphenated())
            .join("game/mods/mod-r-1.0.0.jar");
        std::fs::write(&mod_r_path, b"user-edited-jar-bytes").unwrap();
        let (blocked_mod_plan, blocked_mod_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-r",
                "ver-r2",
                "mod-r-2.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        assert_eq!(blocked_mod_plan.status(), PlanStatus::Blocked);
        assert!(
            engine
                .execute_plan(
                    exec_request(
                        profile.id.as_uuid(),
                        blocked_mod_plan.clone(),
                        blocked_mod_kinds,
                        None
                    ),
                    CancellationToken::new(),
                )
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(&mod_r_path).unwrap(),
            b"user-edited-jar-bytes"
        );

        // Confirmed replacement (`Replace` action when locally_modified) succeeds!
        let tokens: Vec<_> = blocked_mod_plan
            .confirmation_requirements()
            .iter()
            .map(|r| crate::preview::ConfirmationTokenDto::from(&r.token))
            .collect();
        let confs: Vec<_> = blocked_mod_plan
            .confirmation_requirements()
            .iter()
            .map(|r| r.token.confirm())
            .collect();
        let (rep_plan, rep_kinds) = plan_profile_with_revision(
            &storage,
            blocked_mod_plan.revision(),
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-r",
                "ver-r2",
                "mod-r-2.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            tokens,
            None,
        )
        .await;
        let rep_view = engine
            .execute_plan(
                ExecuteInstallRequest {
                    profile_id: profile.id.as_uuid(),
                    plan: rep_plan,
                    context: InstallPlanContext {
                        project_kinds: rep_kinds,
                        confirmations: confs,
                        ..Default::default()
                    },
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(rep_view.counts.replace, 1);
        assert!(!mod_r_path.exists());

        // 3) Cancel during Downloading -> game/ untouched, profile remains Ready!
        let (dl_plan, dl_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![Arc::clone(&provider)],
            vec![selection_input(
                "proj-b",
                "ver-b1",
                "mod-b-1.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let cancel_dl = CancellationToken::new();
        let cancel_dl_c = cancel_dl.clone();
        let engine_c = engine.clone();
        let pid = profile.id;
        let waiter = dl_started.notified();
        let handle = tauri::async_runtime::spawn(async move {
            engine_c
                .execute_plan(
                    exec_request(pid.as_uuid(), dl_plan, dl_kinds, None),
                    cancel_dl_c,
                )
                .await
        });
        waiter.await;
        cancel_dl.cancel();
        let _ = gate_tx.send(());
        let dl_err = handle.await.unwrap().unwrap_err();
        assert_eq!(error_code_of(&dl_err), ErrorCode::ProviderCancelled);
        assert!(
            !storage
                .paths()
                .profiles_root()
                .join(pid.as_hyphenated())
                .join("game/mods/mod-b-1.0.0.jar")
                .exists()
        );

        // 4) Corrupt cached artifact for mod-r 1.0.0 -> cache check catches mismatch & re-downloads or rejects if still corrupt!
        let sha_a1 = sha256_hex(&mod_a1);
        let cached_bin = storage
            .paths()
            .artifact_cache_dir()
            .join(&sha_a1[..2])
            .join(format!("{sha_a1}.bin"));
        std::fs::write(&cached_bin, b"tampered-cache-bytes").unwrap();
        // `mod-r 1.0.0` downgrade hits tampered cache -> DownloadManager evicts corrupted cache and re-fetches valid `/a1.jar` cleanly!
        let (dg_plan, dg_kinds) = plan_profile(
            &storage,
            profile.id.as_uuid(),
            vec![provider],
            vec![selection_input(
                "proj-r",
                "ver-r1",
                "mod-r-1.0.0.jar",
                ContentKind::Mod,
            )],
            vec![],
            vec![],
            None,
        )
        .await;
        let dg_view = engine
            .execute_plan(
                exec_request(profile.id.as_uuid(), dg_plan, dg_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(dg_view.state, InstallTransactionState::Completed);
        assert_eq!(std::fs::read(&mod_r_path).unwrap(), mod_a1);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

mod recovery;
