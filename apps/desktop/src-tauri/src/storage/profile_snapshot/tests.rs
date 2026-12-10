use std::{
    collections::BTreeMap,
    io::Write,
    num::{NonZeroU32, NonZeroU64},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use modhub::{
    dependencies::resolver::preview::{
        InstalledOrigin, PinMode, PlanStatus, StaleReason,
        compute_freshness_snapshot_with_state_digest,
    },
    jobs::JobManager,
    lockfile::{
        InstalledEntryStatus, LOCKFILE_SCHEMA_VERSION, LockfileCorruptionReason, LockfileEntry,
        LockfileHashes, LockfileProvenance, LockfileStatusSummary, MetadataReliability,
        ProfileLockfile, SnapshotWarning,
    },
    matching::{
        Assessment, EvidenceKind, EvidenceOrigin, MatchingEvidence, ProjectPair,
        candidates::KindContext, evaluation::evaluate,
    },
    profiles::{CreateProfileInput, ProfileLoader, UpdateProfileInput},
    providers::{
        Capabilities, Category, ContentKind, ContentProvider, Continuation, Dependency,
        Distribution, DownloadAccess, ExternalKey, File, FileHash, FileId, GameVersion,
        HashAlgorithm, Loader, Operation, Page, PageRequest, Pagination, Project, ProjectId,
        Provenance, ProviderFuture, ReleaseChannel, SearchRequest, Source, SourceError, SourceId,
        Version, VersionDetails, VersionId, VersionReadScope, local::LocalScanLimits,
    },
};
use sha2::{Digest, Sha256};
use tauri::async_runtime::block_on;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::{
    app_paths::{AppPaths, ContentEnumLimits},
    preview::{
        PlanStatusDto, PreviewPolicyInput, PreviewRequest, PreviewSelectionInput, PreviewService,
        SideInput, VerifyFreshnessRequest, execute_profile_preview_plan,
    },
    storage::{Storage, profile_snapshot::ProfileScanOptions},
};

#[test]
fn paged_snapshot_accepts_large_synthetic_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Paged scan"))
            .await
            .unwrap();
        let mods = paths
            .verify_profile_dir(profile.id)
            .unwrap()
            .game
            .join("mods");
        let bytes = make_fabric_jar("fixture", "Snapshot fixture", "1.0.0");
        let cases = if let Ok(count) = std::env::var("MODHUB_SCAN_BENCH_FILES") {
            vec![count.parse().unwrap()]
        } else {
            vec![100, 256, 500, 1000]
        };
        let mut previous = 0;
        for count in cases {
            for index in previous..count {
                std::fs::write(mods.join(format!("mod-{index:04}.jar")), &bytes).unwrap();
            }
            let start = Instant::now();
            let result = storage
                .profile_snapshots()
                .scan_profile(profile.id.as_uuid(), CancellationToken::new())
                .await
                .unwrap();
            println!(
                "scan files={count} elapsed_ms={}",
                start.elapsed().as_millis()
            );
            assert!(
                result.snapshot.complete && !result.snapshot.stale && !result.snapshot.truncated
            );
            assert_eq!(result.snapshot.counts.untracked, count);
            assert_eq!(result.anchor.listing.len(), count);
            previous = count;
        }
        storage.close().await;
    });
}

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
        "depends": { "minecraft": "1.21.1" }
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

fn make_data_pack_zip() -> Vec<u8> {
    make_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"pack_format":48,"description":"DP"}}"#,
        ),
        ("data/demo/function/tick.mcfunction", b"say hi"),
    ])
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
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

struct StubModrinth {
    versions: BTreeMap<ProjectId, Vec<VersionDetails>>,
    on_fetch: Option<Arc<dyn Fn() + Send + Sync>>,
    fetched_once: AtomicBool,
}

impl StubModrinth {
    fn new(items: Vec<VersionDetails>) -> Self {
        let mut versions: BTreeMap<ProjectId, Vec<VersionDetails>> = BTreeMap::new();
        for item in items {
            versions
                .entry(item.version.project.clone())
                .or_default()
                .push(item);
        }
        Self {
            versions,
            on_fetch: None,
            fetched_once: AtomicBool::new(false),
        }
    }

    fn with_on_fetch(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_fetch = Some(hook);
        self
    }
}

impl ContentProvider for StubModrinth {
    fn source(&self) -> Source {
        Source::Modrinth
    }
    fn capabilities(&self) -> &Capabilities {
        static CAPS: std::sync::OnceLock<Capabilities> = std::sync::OnceLock::new();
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
    fn search(&self, _: SearchRequest, _: CancellationToken) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Search)) })
    }
    fn project(&self, _: ProjectId, _: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Project)) })
    }
    fn versions(
        &self,
        id: ProjectId,
        _: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            let items = self
                .versions
                .get(&id)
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
        id: VersionId,
        _: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            if let Some(ref hook) = self.on_fetch
                && !self.fetched_once.swap(true, Ordering::AcqRel)
            {
                hook();
            }
            self.versions
                .values()
                .flatten()
                .find(|d| d.version.id == id)
                .map(|d| VersionDetails {
                    version: d.version.clone(),
                    files: d.files.clone(),
                    dependencies: d.dependencies.clone(),
                })
                .ok_or(SourceError::NotFound)
        })
    }
    fn files(&self, id: VersionId, _: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            self.versions
                .values()
                .flatten()
                .find(|d| d.version.id == id)
                .map(|d| d.files.clone())
                .ok_or(SourceError::NotFound)
        })
    }
    fn dependencies(
        &self,
        id: VersionId,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async move {
            self.versions
                .values()
                .flatten()
                .find(|d| d.version.id == id)
                .map(|d| d.dependencies.clone())
                .ok_or(SourceError::NotFound)
        })
    }
    fn categories(&self, _: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Categories)) })
    }
    fn resolve_hash(
        &self,
        _: modhub::providers::FileHash,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::ResolveHash)) })
    }
    fn dependents(
        &self,
        _: ProjectId,
        _: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependents)) })
    }
    fn download_metadata(&self, _: FileId, _: CancellationToken) -> ProviderFuture<'_, File> {
        Box::pin(async { Err(SourceError::NotFound) })
    }
}

fn mr_version_detail(
    project: &str,
    version: &str,
    ver_num: &str,
    filename: &str,
) -> VersionDetails {
    let proj = mr_project(project);
    let ver = mr_version(version);
    let file = File {
        id: FileId {
            version: ver.clone(),
            external_file: ExternalKey::try_from(filename.to_owned()).unwrap(),
        },
        filename: filename.into(),
        size_bytes: Some(2048),
        hashes: None,
        primary: Some(true),
        download: DownloadAccess::Direct {
            url: format!("https://cdn.modrinth.com/data/{project}/{filename}"),
        },
        provenance: Provenance::default(),
    };
    VersionDetails {
        version: Version {
            id: ver,
            project: proj,
            name: Some(ver_num.into()),
            version_number: Some(ver_num.into()),
            game_versions: Some(vec![GameVersion(
                ExternalKey::try_from("1.21.1".to_owned()).unwrap(),
            )]),
            loaders: Some(vec![Loader::Fabric]),
            channel: Some(ReleaseChannel::Release),
            published_at_unix_ms: Some(1_700_000_000_000),
            provenance: Provenance::default(),
        },
        files: vec![file],
        dependencies: vec![],
    }
}

#[test]
fn snapshot_reconciles_all_six_statuses_and_four_content_types_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Full Matrix Profile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();

        // 1. Managed mod (intact, verified hash + local descriptor)
        let sodium_bytes = make_fabric_jar("sodium", "Sodium", "0.6.0");
        std::fs::write(dirs.game.join("mods/sodium-0.6.0.jar"), &sodium_bytes).unwrap();

        // 2. Manual resource pack (intact)
        let rp_bytes = make_resource_pack_zip();
        std::fs::write(dirs.game.join("resourcepacks/faithful.zip"), &rp_bytes).unwrap();

        // 3. Disabled shader pack in lockfile
        let shader_bytes = make_shader_pack_zip();
        std::fs::write(
            dirs.game.join("shaderpacks/iris.zip.disabled"),
            &shader_bytes,
        )
        .unwrap();

        // 4. Managed datapack inside saves/MyWorld/datapacks
        let dp_dir = dirs.game.join("saves/MyWorld/datapacks");
        std::fs::create_dir_all(&dp_dir).unwrap();
        let dp_bytes = make_data_pack_zip();
        std::fs::write(dp_dir.join("terralith.zip"), &dp_bytes).unwrap();

        // 5. Locally modified mod (bytes differ from lockfile hash)
        let mod_orig_bytes = make_fabric_jar("lithium", "Lithium", "0.12.0");
        let mod_tampered_bytes = make_fabric_jar("lithium", "Lithium Edited", "0.12.1-local");
        std::fs::write(
            dirs.game.join("mods/lithium-0.12.0.jar"),
            &mod_tampered_bytes,
        )
        .unwrap();

        // 6. Missing mod: recorded in lockfile, NOT written to disk

        // 7. Untracked mod dropped manually outside lockfile
        let untracked_bytes = make_fabric_jar("custommod", "Custom", "1.0.0");
        std::fs::write(dirs.game.join("mods/custom.jar"), &untracked_bytes).unwrap();

        // 8. Untracked disabled mod
        let untracked_disabled = make_fabric_jar("offmod", "Off", "0.1.0");
        std::fs::write(
            dirs.game.join("mods/offmod.jar.disabled"),
            &untracked_disabled,
        )
        .unwrap();

        let lockfile = ProfileLockfile {
            schema_version: LOCKFILE_SCHEMA_VERSION,
            profile_id: profile.id,
            profile_revision: profile.revision,
            game_version: profile.game_version.clone(),
            loader: profile.loader,
            loader_version: profile.loader_version.clone(),
            generated_at: "2026-12-10T10:00:00Z".into(),
            entries: vec![
                LockfileEntry {
                    entry_id: "entry-sodium".into(),
                    content_kind: ContentKind::Mod,
                    relative_path: "mods/sodium-0.6.0.jar".into(),
                    filename: "sodium-0.6.0.jar".into(),
                    enabled: true,
                    origin: InstalledOrigin::Managed,
                    pin: PinMode::Version,
                    explicit: true,
                    project: Some(mr_project("sodium")),
                    version: Some(mr_version("sod-060")),
                    file: Some(mr_file_id("sod-060", "sodium-0.6.0.jar")),
                    version_number: Some("0.6.0".into()),
                    size_bytes: Some(sodium_bytes.len() as u64),
                    hashes: LockfileHashes {
                        sha256: Some(sha256_hex(&sodium_bytes)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance {
                        api_version: Some("v2".into()),
                        fetched_at_unix_ms: Some(1_700_000_000_000),
                        official_url: Some("https://modrinth.com/mod/sodium".into()),
                    },
                    installed_at: Some("2026-12-10T10:00:00Z".into()),
                },
                LockfileEntry {
                    entry_id: "entry-rp".into(),
                    content_kind: ContentKind::ResourcePack,
                    relative_path: "resourcepacks/faithful.zip".into(),
                    filename: "faithful.zip".into(),
                    enabled: true,
                    origin: InstalledOrigin::Manual,
                    pin: PinMode::None,
                    explicit: true,
                    project: None,
                    version: None,
                    file: None,
                    version_number: None,
                    size_bytes: Some(rp_bytes.len() as u64),
                    hashes: LockfileHashes {
                        sha256: Some(sha256_hex(&rp_bytes)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance::default(),
                    installed_at: None,
                },
                LockfileEntry {
                    entry_id: "entry-shader".into(),
                    content_kind: ContentKind::ShaderPack,
                    relative_path: "shaderpacks/iris.zip.disabled".into(),
                    filename: "iris.zip.disabled".into(),
                    enabled: false,
                    origin: InstalledOrigin::Managed,
                    pin: PinMode::File,
                    explicit: true,
                    project: Some(mr_project("iris-shader")),
                    version: Some(mr_version("is-1")),
                    file: Some(mr_file_id("is-1", "iris.zip")),
                    version_number: Some("1.0.0".into()),
                    size_bytes: Some(shader_bytes.len() as u64),
                    hashes: LockfileHashes {
                        sha256: Some(sha256_hex(&shader_bytes)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance::default(),
                    installed_at: None,
                },
                LockfileEntry {
                    entry_id: "entry-dp".into(),
                    content_kind: ContentKind::DataPack,
                    relative_path: "saves/MyWorld/datapacks/terralith.zip".into(),
                    filename: "terralith.zip".into(),
                    enabled: true,
                    origin: InstalledOrigin::Managed,
                    pin: PinMode::None,
                    explicit: true,
                    project: Some(mr_project("terralith")),
                    version: Some(mr_version("t-1")),
                    file: Some(mr_file_id("t-1", "terralith.zip")),
                    version_number: Some("2.5.0".into()),
                    size_bytes: Some(dp_bytes.len() as u64),
                    hashes: LockfileHashes {
                        sha256: Some(sha256_hex(&dp_bytes)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance::default(),
                    installed_at: None,
                },
                LockfileEntry {
                    entry_id: "entry-lithium".into(),
                    content_kind: ContentKind::Mod,
                    relative_path: "mods/lithium-0.12.0.jar".into(),
                    filename: "lithium-0.12.0.jar".into(),
                    enabled: true,
                    origin: InstalledOrigin::Managed,
                    pin: PinMode::None,
                    explicit: true,
                    project: Some(mr_project("lithium")),
                    version: Some(mr_version("lit-012")),
                    file: Some(mr_file_id("lit-012", "lithium-0.12.0.jar")),
                    version_number: Some("0.12.0".into()),
                    size_bytes: Some(mod_orig_bytes.len() as u64),
                    hashes: LockfileHashes {
                        sha256: Some(sha256_hex(&mod_orig_bytes)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance::default(),
                    installed_at: None,
                },
                LockfileEntry {
                    entry_id: "entry-missing".into(),
                    content_kind: ContentKind::Mod,
                    relative_path: "mods/ghost-1.0.0.jar".into(),
                    filename: "ghost-1.0.0.jar".into(),
                    enabled: true,
                    origin: InstalledOrigin::Managed,
                    pin: PinMode::None,
                    explicit: true,
                    project: Some(mr_project("ghost")),
                    version: Some(mr_version("gh-1")),
                    file: Some(mr_file_id("gh-1", "ghost-1.0.0.jar")),
                    version_number: Some("1.0.0".into()),
                    size_bytes: Some(512),
                    hashes: LockfileHashes {
                        sha256: Some("f".repeat(64)),
                        sha1: None,
                        sha512: None,
                    },
                    provenance: LockfileProvenance::default(),
                    installed_at: None,
                },
            ],
        };
        let lockfile_bytes = serde_json::to_vec_pretty(&lockfile).unwrap();
        std::fs::write(dirs.root.join("lockfile.json"), &lockfile_bytes).unwrap();

        let resolved = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        let snap = &resolved.snapshot;
        assert!(snap.complete);
        assert!(!snap.stale);
        assert!(!snap.truncated);
        assert!(snap.warnings.is_empty());
        assert!(matches!(
            snap.lockfile,
            LockfileStatusSummary::Valid { entry_count: 6, .. }
        ));
        assert_eq!(snap.counts.managed, 2); // sodium + terralith
        assert_eq!(snap.counts.manual, 1); // faithful
        assert_eq!(snap.counts.disabled, 2); // iris.zip.disabled + offmod.jar.disabled
        assert_eq!(snap.counts.locally_modified, 1); // lithium
        assert_eq!(snap.counts.missing, 1); // ghost
        assert_eq!(snap.counts.untracked, 1); // custom.jar

        let sodium = snap
            .entries
            .iter()
            .find(|e| e.key == "entry-sodium")
            .unwrap();
        assert_eq!(sodium.status, InstalledEntryStatus::Managed);
        assert_eq!(
            sodium.metadata_reliability,
            MetadataReliability::VerifiedLockfileAndLocal
        );
        assert_eq!(sodium.declared_mod_ids, vec!["sodium"]);

        let lithium = snap
            .entries
            .iter()
            .find(|e| e.key == "entry-lithium")
            .unwrap();
        assert_eq!(lithium.status, InstalledEntryStatus::LocallyModified);
        assert!(lithium.locally_modified);
        assert_eq!(lithium.version_number.as_deref(), Some("0.12.1-local"));
        assert_eq!(
            lithium.metadata_reliability,
            MetadataReliability::LocalDescriptorOnly
        );

        let ghost = snap
            .entries
            .iter()
            .find(|e| e.key == "entry-missing")
            .unwrap();
        assert_eq!(ghost.status, InstalledEntryStatus::Missing);
        assert!(!ghost.present_on_disk);

        let untracked = snap
            .entries
            .iter()
            .find(|e| e.relative_path == "mods/custom.jar")
            .unwrap();
        assert_eq!(untracked.status, InstalledEntryStatus::Untracked);
        assert_eq!(untracked.origin, InstalledOrigin::Unknown);
        assert!(!untracked.in_lockfile);
        assert!(untracked.project.is_none()); // Never fabricates remote identity!
        assert_eq!(untracked.declared_mod_ids, vec!["custommod"]);

        // Resolver snapshot excludes Missing and Disabled entries so Resolver does NOT emit Keep for missing/disabled!
        let resolver_snap = snap.to_resolver_snapshot();
        assert!(
            !resolver_snap
                .entries
                .iter()
                .any(|e| e.key == "entry-missing")
        );
        assert!(
            !resolver_snap
                .entries
                .iter()
                .any(|e| e.key == "entry-shader")
        );
        assert!(
            resolver_snap
                .entries
                .iter()
                .any(|e| e.key == "entry-sodium")
        );
        assert!(
            resolver_snap
                .entries
                .iter()
                .any(|e| e.key == "entry-lithium")
        );
        assert!(
            resolver_snap
                .entries
                .iter()
                .any(|e| e.key == "untracked:mods/custom.jar")
        );

        // Selecting the missing mod (`ghost`) in PreviewService proposes `install` (NOT `keep`)!
        let provider: Arc<dyn ContentProvider> = Arc::new(StubModrinth::new(vec![
            mr_version_detail("ghost", "gh-1", "1.0.0", "ghost-1.0.0.jar"),
            mr_version_detail("sodium", "sod-060", "0.6.0", "sodium-0.6.0.jar"),
            mr_version_detail("lithium", "lit-012", "0.12.0", "lithium-0.12.0.jar"),
            mr_version_detail("terralith", "t-1", "2.5.0", "terralith.zip"),
        ]));
        let preview_service = PreviewService::new();
        let jobs = JobManager::new();
        let plan_dto = preview_service
            .run_preview(
                PreviewRequest {
                    revision: Uuid::new_v4(),
                    profile_id: Some(profile.id.as_uuid()),
                    game_version: "1.20.1".into(), // Intentionally stale: backend MUST use trusted profile 1.21.1!
                    loader: Loader::Forge, // Intentionally stale: backend MUST use trusted profile Fabric!
                    loader_version: None,
                    java_version: Some("21".into()),
                    side: Some(SideInput::Client),
                    datapack_world: Some("MyWorld".into()),
                    roots: vec![PreviewSelectionInput {
                        project: mr_project("ghost"),
                        version: mr_version("gh-1"),
                        file: None,
                        kind: Some(ContentKind::Mod),
                    }],
                    policy: PreviewPolicyInput::default(),
                    relationship_choices: vec![],
                    removals: vec![],
                    confirmations: vec![],
                },
                vec![provider],
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        assert_eq!(plan_dto.environment.game_version, "1.21.1");
        assert_eq!(plan_dto.environment.loader, Loader::Fabric);
        assert!(
            plan_dto.actions.iter().any(|a| {
                a.kind == "install"
                    && a.target
                        .as_ref()
                        .is_some_and(|t| t.project == mr_project("ghost"))
            }),
            "missing lockfile entry must be installed, not kept"
        );
        // Untracked custom.jar is preserved (never auto-removed)
        assert!(plan_dto.actions.iter().any(|a| {
            a.kind == "keep"
                && a.installed
                    .as_ref()
                    .is_some_and(|i| i.key == "untracked:mods/custom.jar")
        }));

        // Read-only guarantee: lockfile and files on disk are byte-for-byte unchanged!
        assert_eq!(
            std::fs::read(dirs.root.join("lockfile.json")).unwrap(),
            lockfile_bytes
        );
        assert_eq!(
            std::fs::read(dirs.game.join("mods/custom.jar")).unwrap(),
            untracked_bytes
        );
        assert!(!dirs.game.join("mods/ghost-1.0.0.jar").exists());

        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn corrupted_and_unsupported_lockfile_mark_snapshot_incomplete_while_scanning_disk() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Corrupt Lockfile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();
        std::fs::write(
            dirs.game.join("mods/present.jar"),
            make_fabric_jar("present", "Present", "1.0.0"),
        )
        .unwrap();

        // Case 1: invalid JSON lockfile
        std::fs::write(dirs.root.join("lockfile.json"), b"{not valid json").unwrap();
        let corrupt = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        assert!(!corrupt.snapshot.complete);
        assert_eq!(
            corrupt.snapshot.lockfile,
            LockfileStatusSummary::Corrupted {
                reason: LockfileCorruptionReason::InvalidJson
            }
        );
        assert_eq!(corrupt.snapshot.counts.untracked, 1);

        // Case 2: unsupported future schema_version
        std::fs::write(
            dirs.root.join("lockfile.json"),
            r#"{"schema_version":99,"future":true}"#,
        )
        .unwrap();
        let future = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        assert!(!future.snapshot.complete);
        assert_eq!(
            future.snapshot.lockfile,
            LockfileStatusSummary::UnsupportedVersion { schema_version: 99 }
        );
        assert_eq!(future.snapshot.counts.untracked, 1);

        // Case 3: path traversal inside lockfile.json is rejected as Corrupted(InvalidPath)
        let evil_lock = serde_json::json!({
            "schema_version": 1,
            "profile_id": profile.id,
            "profile_revision": profile.revision,
            "game_version": "1.21.1",
            "loader": "fabric",
            "loader_version": "0.16.4",
            "generated_at": "2026-12-10T10:00:00Z",
            "entries": [{
                "entry_id": "escape",
                "content_kind": "mod",
                "relative_path": "../outside.jar",
                "filename": "outside.jar",
                "enabled": true,
                "origin": "managed",
                "pin": "none",
                "explicit": true
            }]
        });
        std::fs::write(
            dirs.root.join("lockfile.json"),
            serde_json::to_vec(&evil_lock).unwrap(),
        )
        .unwrap();
        let traversal = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        assert!(!traversal.snapshot.complete);
        assert_eq!(
            traversal.snapshot.lockfile,
            LockfileStatusSummary::Corrupted {
                reason: LockfileCorruptionReason::InvalidPath
            }
        );

        storage.close().await;
    });
}

#[test]
fn concurrent_modification_during_scan_and_planning_marks_result_stale_and_blocks_verify_executable()
 {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Concurrent Profile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();
        let mod_path = dirs.game.join("mods/a.jar");
        std::fs::write(&mod_path, make_fabric_jar("moda", "Mod A", "1.0.0")).unwrap();

        // 1. Concurrent file addition mid-scan detected by hook
        let extra_path = dirs.game.join("mods/mid_scan.jar");
        let extra_clone = extra_path.clone();
        let mid_scan = storage
            .profile_snapshots()
            .scan_profile_with_hook(
                profile.id.as_uuid(),
                ProfileScanOptions::default(),
                CancellationToken::new(),
                move || {
                    std::fs::write(&extra_clone, b"appeared-during-scan").unwrap();
                },
            )
            .await
            .unwrap();
        assert!(mid_scan.snapshot.stale);
        assert!(!mid_scan.snapshot.complete);
        assert!(
            mid_scan
                .snapshot
                .warnings
                .contains(&SnapshotWarning::ConcurrentChangeDetected)
        );
        std::fs::remove_file(&extra_path).unwrap();

        // 2. Concurrent change DURING Resolver execution downgrades plan & fails verify_executable!
        let during_plan_path = dirs.game.join("mods/during_plan.jar");
        let during_plan_clone = during_plan_path.clone();
        let provider: Arc<dyn ContentProvider> = Arc::new(
            StubModrinth::new(vec![mr_version_detail(
                "newmod",
                "nm-1",
                "1.0.0",
                "newmod-1.0.0.jar",
            )])
            .with_on_fetch(Arc::new(move || {
                std::fs::write(&during_plan_clone, b"appeared-during-plan").unwrap();
            })),
        );
        let req = PreviewRequest {
            revision: Uuid::new_v4(),
            profile_id: Some(profile.id.as_uuid()),
            game_version: "1.21.1".into(),
            loader: Loader::Fabric,
            loader_version: Some("0.16.4".into()),
            java_version: Some("21".into()),
            side: Some(SideInput::Client),
            datapack_world: None,
            roots: vec![PreviewSelectionInput {
                project: mr_project("newmod"),
                version: mr_version("nm-1"),
                file: None,
                kind: Some(ContentKind::Mod),
            }],
            policy: PreviewPolicyInput::default(),
            relationship_choices: vec![],
            removals: vec![],
            confirmations: vec![],
        };
        let (plan, snap_opt, _, _) = execute_profile_preview_plan(
            req.clone(),
            &[provider],
            &[],
            Some(&storage),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let snap = snap_opt.unwrap();
        assert!(snap.stale);
        assert!(!snap.complete);
        assert_ne!(plan.status(), PlanStatus::FullyResolved);
        let exec_check = plan.verify_executable(plan.freshness());
        assert!(!exec_check.is_fresh());
        match exec_check {
            modhub::dependencies::resolver::preview::FreshnessCheck::Stale(reasons) => {
                assert!(reasons.contains(&StaleReason::ConcurrentModification));
                assert!(reasons.contains(&StaleReason::IncompleteSnapshot));
            }
            _ => panic!("expected verify_executable to reject stale/incomplete plan"),
        }

        // 3. Freshness check detects profile revision update and disk changes
        let updated = storage
            .profiles()
            .update(UpdateProfileInput {
                id: profile.id.as_uuid(),
                expected_revision: profile.revision,
                name: Some("Renamed".into()),
                description: None,
                icon: None,
                java_selection: None,
                jvm_memory_mb: None,
                jvm_args: None,
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap();
        assert_ne!(updated.revision, profile.revision);

        let preview_service = PreviewService::new();
        let check_dto = preview_service
            .verify_freshness(
                VerifyFreshnessRequest {
                    expected: crate::preview::FreshnessSnapshotDto::from(plan.freshness()),
                    request: req,
                },
                &[],
                Some(&storage),
            )
            .await
            .unwrap();
        assert!(!check_dto.fresh);
        assert!(
            check_dto
                .reasons
                .contains(&"profile_revision_mismatch".to_owned())
        );
        assert!(check_dto.reasons.contains(&"inputs_changed".to_owned()));

        storage.close().await;
    });
}

#[test]
fn cancellation_and_resource_limits_behave_safely() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Limits Profile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();

        let bytes_1 = make_fabric_jar("m1", "M1", "1.0.0");
        let bytes_2 = make_fabric_jar("m2", "M2", "1.0.0");
        let bytes_3 = make_fabric_jar("m3", "M3", "1.0.0");
        std::fs::write(dirs.game.join("mods/01.jar"), &bytes_1).unwrap();
        std::fs::write(dirs.game.join("mods/02.jar"), &bytes_2).unwrap();
        std::fs::write(dirs.game.join("mods/03.jar"), &bytes_3).unwrap();

        // Pre-cancelled token aborts cleanly with PROVIDER_CANCELLED
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), cancel)
            .await
            .err()
            .unwrap();
        let err_json = serde_json::to_value(&err).unwrap();
        assert_eq!(err_json["code"], "PROVIDER_CANCELLED");

        // Tight max_files limit = 2 truncates cleanly and marks snapshot incomplete
        let lockfile = ProfileLockfile {
            schema_version: LOCKFILE_SCHEMA_VERSION,
            profile_id: profile.id,
            profile_revision: profile.revision,
            game_version: profile.game_version.clone(),
            loader: profile.loader,
            loader_version: profile.loader_version.clone(),
            generated_at: "2026-12-10T10:00:00Z".into(),
            entries: vec![LockfileEntry {
                entry_id: "entry-03".into(),
                content_kind: ContentKind::Mod,
                relative_path: "mods/03.jar".into(),
                filename: "03.jar".into(),
                enabled: true,
                origin: InstalledOrigin::Managed,
                pin: PinMode::None,
                explicit: true,
                project: None,
                version: None,
                file: None,
                version_number: Some("1.0.0".into()),
                size_bytes: Some(bytes_3.len() as u64),
                hashes: LockfileHashes {
                    sha256: Some(sha256_hex(&bytes_3)),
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

        let limited = storage
            .profile_snapshots()
            .scan_profile_with_options(
                profile.id.as_uuid(),
                ProfileScanOptions {
                    enum_limits: ContentEnumLimits::default(),
                    local_limits: LocalScanLimits {
                        max_files: 2,
                        max_file_bytes: 1024 * 1024,
                        max_total_bytes: 10 * 1024 * 1024,
                    },
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(limited.snapshot.truncated);
        assert!(!limited.snapshot.complete);
        assert!(
            limited
                .snapshot
                .warnings
                .iter()
                .any(|w| matches!(w, SnapshotWarning::ScanLimitReached { .. }))
        );
        // 03.jar existed on disk during enumeration; it must NOT be falsely classified as Missing!
        let e3 = limited
            .snapshot
            .entries
            .iter()
            .find(|e| e.key == "entry-03")
            .unwrap();
        assert_ne!(e3.status, InstalledEntryStatus::Missing);
        assert!(e3.present_on_disk);
        assert_eq!(e3.metadata_reliability, MetadataReliability::Unavailable);

        storage.close().await;
    });
}

#[test]
fn empty_profile_preview_and_high_confidence_non_confirmation_guard() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Empty Build"))
            .await
            .unwrap();

        // Empty build preview on an empty profile succeeds with Blocked status and 0 actions
        let preview_service = PreviewService::new();
        let jobs = JobManager::new();
        let empty_plan = preview_service
            .run_preview(
                PreviewRequest {
                    revision: Uuid::new_v4(),
                    profile_id: Some(profile.id.as_uuid()),
                    game_version: "1.21.1".into(),
                    loader: Loader::Fabric,
                    loader_version: Some("0.16.4".into()),
                    java_version: None,
                    side: Some(SideInput::Client),
                    datapack_world: None,
                    roots: vec![],
                    policy: PreviewPolicyInput::default(),
                    relationship_choices: vec![],
                    removals: vec![],
                    confirmations: vec![],
                },
                vec![],
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        assert_eq!(empty_plan.status, PlanStatusDto::Blocked);
        assert!(empty_plan.actions.is_empty());
        assert!(empty_plan.profile_snapshot.as_ref().unwrap().complete);

        // Verify high_confidence is NEVER treated as confirmed canonical identity
        let mr_id = mr_project("alpha");
        let cf_id = ProjectId(SourceId::Curseforge(NonZeroU32::new(777).unwrap()));
        let pair: ProjectPair = (mr_id.clone(), cf_id.clone()).try_into().unwrap();
        let sha512 = "a".repeat(128);
        let mk_origin = |proj: &ProjectId, with_file: bool| EvidenceOrigin {
            project: proj.clone(),
            artifact: with_file.then(|| {
                modhub::matching::Artifact::File(FileId {
                    version: VersionId(proj.0.clone()),
                    external_file: ExternalKey::try_from("alpha.jar".to_owned()).unwrap(),
                })
            }),
            observed_at_unix_ms: Some(1_700_000_000_000),
        };
        let eval = evaluate(
            &pair,
            NonZeroU64::new(1).unwrap(),
            KindContext::Shared,
            &[
                MatchingEvidence {
                    kind: EvidenceKind::Repository {
                        project_specific: true,
                    },
                    left: mk_origin(&mr_id, false),
                    right: mk_origin(&cf_id, false),
                },
                MatchingEvidence {
                    kind: EvidenceKind::FileHash {
                        digest: FileHash {
                            algorithm: HashAlgorithm::Sha512,
                            digest: ExternalKey::try_from(sha512).unwrap(),
                        },
                    },
                    left: mk_origin(&mr_id, true),
                    right: mk_origin(&cf_id, true),
                },
            ],
        )
        .unwrap();
        assert_eq!(eval.assessment.status, Assessment::HighConfidence);
        assert_ne!(eval.assessment.status, Assessment::Confirmed);

        // Compute freshness helper stays consistent
        let req = modhub::dependencies::resolver::ResolveRequest {
            revision: Uuid::new_v4(),
            roots: &[],
            game_version: GameVersion(ExternalKey::try_from("1.21.1".to_owned()).unwrap()),
            loader: Loader::Fabric,
            memberships: &[],
            observations: &[],
        };
        let inputs = modhub::dependencies::compatibility::Inputs::default();
        let snap = modhub::dependencies::resolver::preview::InstalledSnapshot {
            profile_revision: profile.revision,
            entries: vec![],
        };
        let policy = modhub::dependencies::resolver::preview::InstallationPolicy::default();
        let choices = std::collections::BTreeSet::new();
        let recon = modhub::dependencies::resolver::preview::ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap,
            removals: &[],
            confirmations: &[],
        };
        let f1 = compute_freshness_snapshot_with_state_digest(&req, &inputs, &recon, Some("aa"))
            .unwrap();
        let f2 = compute_freshness_snapshot_with_state_digest(&req, &inputs, &recon, Some("bb"))
            .unwrap();
        assert_ne!(f1.snapshot_fingerprint, f2.snapshot_fingerprint);

        jobs.shutdown().await;
        storage.close().await;
    });
}

#[cfg(windows)]
#[test]
fn junction_inside_profile_content_and_lockfile_is_denied() {
    use std::process::Command;

    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.jar"), b"outside-secret").unwrap();

    let paths = AppPaths::from_root(temp.path()).unwrap();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Junction Profile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();

        // Replace `mods/` with a Windows NTFS junction pointing outside the profile!
        std::fs::remove_dir(dirs.game.join("mods")).unwrap();
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                dirs.game.join("mods").to_str().unwrap(),
                outside.path().to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J must succeed on Windows");

        let err = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .err()
            .expect("junction mods/ must be rejected");
        let err_json = serde_json::to_value(&err).unwrap();
        assert_eq!(err_json["code"], "PATH_INVALID");

        // Restore real mods/ and place a junction under saves/EvilWorld
        std::fs::remove_dir(dirs.game.join("mods")).unwrap();
        std::fs::create_dir(dirs.game.join("mods")).unwrap();
        let evil_world = dirs.game.join("saves/EvilWorld");
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                evil_world.to_str().unwrap(),
                outside.path().to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());

        let err2 = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .err()
            .expect("junction saves/EvilWorld must be rejected");
        assert_eq!(serde_json::to_value(&err2).unwrap()["code"], "PATH_INVALID");

        storage.close().await;
    });
}

#[test]
fn bounded_synthetic_scan_separates_io_enumeration_from_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Synthetic Timing"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();
        for i in 0..12 {
            let jar = make_fabric_jar(&format!("mod_{i}"), &format!("Mod {i}"), "1.0.0");
            std::fs::write(dirs.game.join(format!("mods/mod_{i:02}.jar")), jar).unwrap();
        }

        let t_enum_start = Instant::now();
        let enum_res = paths
            .enumerate_profile_content(
                profile.id,
                ContentEnumLimits::default(),
                &CancellationToken::new(),
            )
            .unwrap();
        let enum_elapsed = t_enum_start.elapsed();
        assert_eq!(enum_res.files.len(), 12);

        let t_scan_start = Instant::now();
        let resolved = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .unwrap();
        let total_elapsed = t_scan_start.elapsed();
        assert_eq!(resolved.snapshot.counts.untracked, 12);
        assert!(resolved.snapshot.complete);
        let _ = (enum_elapsed, total_elapsed, Path::new("mods"));

        storage.close().await;
    });
}

#[test]
fn q3_security_regressions_sanitize_metadata_enforce_limits_worlds_busy_state_and_kind_trust() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Q3 Regression Profile"))
            .await
            .unwrap();
        let dirs = paths.verify_profile_dir(profile.id).unwrap();

        // H1: Untracked jar with 2048-byte version containing ANSI control chars is sanitized cleanly
        let evil_version = format!("\u{001b}[31m{}", "9".repeat(2_048));
        let evil_jar = make_fabric_jar("evilver", "EvilVer", &evil_version);
        std::fs::write(dirs.game.join("mods/evilver.jar"), &evil_jar).unwrap();

        // M1: Lockfile marks `sodium` as ContentKind::Mod; frontend tries to spoof `resource_pack`
        let sodium_bytes = make_fabric_jar("sodium", "Sodium", "0.6.0");
        std::fs::write(dirs.game.join("mods/sodium-0.6.0.jar"), &sodium_bytes).unwrap();
        let lockfile = ProfileLockfile {
            schema_version: LOCKFILE_SCHEMA_VERSION,
            profile_id: profile.id,
            profile_revision: profile.revision,
            game_version: profile.game_version.clone(),
            loader: profile.loader,
            loader_version: profile.loader_version.clone(),
            generated_at: "2026-12-10T10:00:00Z".into(),
            entries: vec![LockfileEntry {
                entry_id: "entry-sodium".into(),
                content_kind: ContentKind::Mod,
                relative_path: "mods/sodium-0.6.0.jar".into(),
                filename: "sodium-0.6.0.jar".into(),
                enabled: true,
                origin: InstalledOrigin::Managed,
                pin: PinMode::None,
                explicit: true,
                project: Some(mr_project("sodium")),
                version: Some(mr_version("sod-060")),
                file: Some(mr_file_id("sod-060", "sodium-0.6.0.jar")),
                version_number: Some("0.6.0".into()),
                size_bytes: Some(sodium_bytes.len() as u64),
                hashes: LockfileHashes {
                    sha256: Some(sha256_hex(&sodium_bytes)),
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

        // M2: 3 worlds with max_worlds = 2 must still scan ALL 2 kept worlds (not break after 1)
        for w in ["WorldA", "WorldB", "WorldC"] {
            let dp_dir = dirs.game.join(format!("saves/{w}/datapacks"));
            std::fs::create_dir_all(&dp_dir).unwrap();
            std::fs::write(dp_dir.join(format!("{w}.zip")), make_data_pack_zip()).unwrap();
        }
        let limited_worlds = storage
            .profile_snapshots()
            .scan_profile_with_options(
                profile.id.as_uuid(),
                ProfileScanOptions {
                    enum_limits: ContentEnumLimits {
                        max_worlds: 2,
                        max_dir_entries: 100,
                        max_total_entries: 100,
                    },
                    local_limits: LocalScanLimits::default(),
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(limited_worlds.snapshot.truncated);
        assert!(
            limited_worlds
                .snapshot
                .entries
                .iter()
                .any(|e| e.relative_path == "saves/WorldA/datapacks/WorldA.zip")
        );
        assert!(
            limited_worlds
                .snapshot
                .entries
                .iter()
                .any(|e| e.relative_path == "saves/WorldB/datapacks/WorldB.zip")
        );
        assert!(
            !limited_worlds
                .snapshot
                .entries
                .iter()
                .any(|e| e.relative_path == "saves/WorldC/datapacks/WorldC.zip")
        );

        // H1 check: evilver.jar version_number sanitized to None (no panic or InvalidRequest)
        let evil_entry = limited_worlds
            .snapshot
            .entries
            .iter()
            .find(|e| e.relative_path == "mods/evilver.jar")
            .unwrap();
        assert_eq!(evil_entry.version_number, None);

        // M1 + H3 check: preview succeeds despite evilver.jar, preserves trusted `mods` bucket
        // over spoofed frontend `resource_pack` kind, and binds `datapack_world` into freshness!
        let provider: Arc<dyn ContentProvider> =
            Arc::new(StubModrinth::new(vec![mr_version_detail(
                "sodium",
                "sod-060",
                "0.6.0",
                "sodium-0.6.0.jar",
            )]));
        let preview_service = PreviewService::new();
        let jobs = JobManager::new();
        let mut req = PreviewRequest {
            revision: Uuid::new_v4(),
            profile_id: Some(profile.id.as_uuid()),
            game_version: "1.21.1".into(),
            loader: Loader::Fabric,
            loader_version: Some("0.16.4".into()),
            java_version: Some("21".into()),
            side: Some(SideInput::Client),
            datapack_world: Some("WorldA".into()),
            roots: vec![PreviewSelectionInput {
                project: mr_project("sodium"),
                version: mr_version("sod-060"),
                file: None,
                kind: Some(ContentKind::ResourcePack), // Spoofed by frontend!
            }],
            policy: PreviewPolicyInput::default(),
            relationship_choices: vec![],
            removals: vec![],
            confirmations: vec![],
        };
        let plan_dto = preview_service
            .run_preview(
                req.clone(),
                vec![provider],
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        let sodium_action = plan_dto
            .actions
            .iter()
            .find(|a| {
                a.installed
                    .as_ref()
                    .is_some_and(|i| i.key == "entry-sodium")
            })
            .unwrap();
        assert_eq!(sodium_action.target_location.bucket, "mods");

        // H3: Changing datapack_world from WorldA -> WorldB invalidates freshness!
        req.datapack_world = Some("WorldB".into());
        let world_changed = preview_service
            .verify_freshness(
                VerifyFreshnessRequest {
                    expected: plan_dto.freshness.clone(),
                    request: req,
                },
                &[],
                Some(&storage),
            )
            .await
            .unwrap();
        assert!(!world_changed.fresh);
        assert!(world_changed.reasons.contains(&"inputs_changed".to_owned()));

        // M4: Busy (`installing`) profile rejects snapshot scan with PROFILE_LOCKED
        storage
            .profiles()
            .transition_state(
                profile.id.as_uuid(),
                profile.revision,
                modhub::profiles::ProfileState::Installing,
                "test_busy",
            )
            .await
            .unwrap();
        let busy_err = storage
            .profile_snapshots()
            .scan_profile(profile.id.as_uuid(), CancellationToken::new())
            .await
            .err()
            .unwrap();
        assert_eq!(
            serde_json::to_value(&busy_err).unwrap()["code"],
            "PROFILE_LOCKED"
        );

        jobs.shutdown().await;
        storage.close().await;
    });
}
