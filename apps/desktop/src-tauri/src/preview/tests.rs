use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::{
    dependencies::resolver::preview::PlanStatus,
    jobs::JobManager,
    providers::{
        Capabilities, Category, ContentKind, ContentProvider, Dependency, DependencyKind,
        Distribution, DownloadAccess, ExternalKey, File, FileId, GameVersion, Loader, Operation,
        Page, PageRequest, Pagination, Project, ProjectId, Provenance, ProviderFuture,
        ReleaseChannel, SearchRequest, Source, SourceError, SourceId, Version, VersionDetails,
        VersionId, VersionReadScope, with_cancellation,
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;

struct MockProvider {
    source: Source,
    capabilities: Capabilities,
    versions: BTreeMap<ProjectId, Vec<VersionDetails>>,
    delay: Duration,
    fail_with: Option<SourceError>,
    calls: Mutex<usize>,
}

impl MockProvider {
    fn new(source: Source, items: impl IntoIterator<Item = VersionDetails>) -> Self {
        let mut versions: BTreeMap<ProjectId, Vec<VersionDetails>> = BTreeMap::new();
        for item in items {
            versions
                .entry(item.version.project.clone())
                .or_default()
                .push(item);
        }
        Self {
            source,
            capabilities: Capabilities {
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
            },
            versions,
            delay: Duration::ZERO,
            fail_with: None,
            calls: Mutex::new(0),
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn failing(source: Source, error: SourceError) -> Self {
        let mut provider = Self::new(source, []);
        provider.fail_with = Some(error);
        provider
    }
}

impl ContentProvider for MockProvider {
    fn source(&self) -> Source {
        self.source
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn search(
        &self,
        _request: SearchRequest,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Search)) })
    }

    fn project(&self, id: ProjectId, _cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        if id == mr_project("workspace-pack") {
            return Box::pin(async move {
                Ok(Project {
                    id,
                    title: "Workspace pack".into(),
                    slug: None,
                    summary: None,
                    kinds: Some(vec![ContentKind::ResourcePack]),
                    categories: None,
                    game_versions: None,
                    loaders: None,
                    license: None,
                    provenance: Provenance::default(),
                })
            });
        }
        Box::pin(async { Err(SourceError::Unsupported(Operation::Project)) })
    }

    fn versions(
        &self,
        project: ProjectId,
        _page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            *self.calls.lock().unwrap() += 1;
            if !self.delay.is_zero() {
                with_cancellation(&cancel, async {
                    tokio::time::sleep(self.delay).await;
                    Ok(())
                })
                .await?;
            }
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            if let Some(ref error) = self.fail_with {
                return Err(error.clone());
            }
            let list = self
                .versions
                .get(&project)
                .ok_or(SourceError::NotFound)?
                .iter()
                .map(|d| d.version.clone())
                .collect();
            Ok(Page {
                items: list,
                total: None,
                continuation: modhub::providers::Continuation::End,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            *self.calls.lock().unwrap() += 1;
            if !self.delay.is_zero() {
                with_cancellation(&cancel, async {
                    tokio::time::sleep(self.delay).await;
                    Ok(())
                })
                .await?;
            }
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            if let Some(ref error) = self.fail_with {
                return Err(error.clone());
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
        Box::pin(async { Err(SourceError::Unsupported(Operation::Categories)) })
    }

    fn resolve_hash(
        &self,
        _hash: modhub::providers::FileHash,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::ResolveHash)) })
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

fn error_code_str(err: &AppError) -> String {
    serde_json::to_value(err).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn key(s: &str) -> ExternalKey {
    ExternalKey::try_from(s.to_owned()).unwrap()
}

fn mr_project(id: &str) -> ProjectId {
    ProjectId(SourceId::Modrinth(key(id)))
}

fn mr_version(id: &str) -> VersionId {
    VersionId(SourceId::Modrinth(key(id)))
}

fn cf_project(id: u32) -> ProjectId {
    ProjectId(SourceId::Curseforge(NonZeroU32::new(id).unwrap()))
}

fn cf_version(id: u32) -> VersionId {
    VersionId(SourceId::Curseforge(NonZeroU32::new(id).unwrap()))
}

fn make_file(version: &VersionId, name: &str, size: Option<u64>, access: DownloadAccess) -> File {
    let mut provenance = Provenance {
        api_version: Some("v2".into()),
        fetched_at_unix_ms: Some(1_700_000_000_000),
        official_url: Some("https://modrinth.com/mod/example".into()),
        source_metadata: BTreeMap::new(),
    };
    provenance
        .source_metadata
        .insert("internal_secret_token".into(), json!("do-not-expose"));
    File {
        id: FileId {
            version: version.clone(),
            external_file: key(name),
        },
        filename: name.into(),
        size_bytes: size,
        hashes: None,
        primary: Some(true),
        download: access,
        provenance,
    }
}

fn mr_details(
    project: &str,
    version: &str,
    number: &str,
    channel: ReleaseChannel,
    game: &str,
    loader: Loader,
    deps: Vec<Dependency>,
) -> VersionDetails {
    let vid = mr_version(version);
    let file = make_file(
        &vid,
        &format!("{project}-{number}.jar"),
        Some(1024),
        DownloadAccess::Direct {
            url: format!("https://cdn.modrinth.com/data/{project}/{version}.jar"),
        },
    );
    VersionDetails {
        version: Version {
            id: vid,
            project: mr_project(project),
            name: Some(format!("{project} {number}")),
            version_number: Some(number.into()),
            game_versions: Some(vec![GameVersion(key(game))]),
            loaders: Some(vec![loader]),
            channel: Some(channel),
            published_at_unix_ms: Some(100),
            provenance: Provenance::default(),
        },
        files: vec![file],
        dependencies: deps,
    }
}

fn mr_dep(origin: &str, target: &str, kind: DependencyKind) -> Dependency {
    Dependency {
        origin: mr_version(origin),
        origin_file: None,
        kind,
        target_project: Some(mr_project(target)),
        target_version: None,
        filename: None,
        constraint: None,
        provenance: Provenance::default(),
    }
}

fn base_request(roots: Vec<PreviewSelectionInput>) -> PreviewRequest {
    PreviewRequest {
        revision: Uuid::new_v4(),
        profile_id: None,
        game_version: "1.21.1".into(),
        loader: Loader::Fabric,
        loader_version: Some("0.16.4".into()),
        java_version: Some("21".into()),
        side: Some(SideInput::Client),
        datapack_world: None,
        roots,
        policy: PreviewPolicyInput::default(),
        relationship_choices: vec![],
        removals: vec![],
        confirmations: vec![],
    }
}

#[test]
fn validation_rejects_invalid_inputs_and_world_traversal() {
    let mut bad_rev = base_request(vec![PreviewSelectionInput {
        project: mr_project("a"),
        version: mr_version("a1"),
        file: None,
        kind: Some(ContentKind::Mod),
    }]);
    bad_rev.revision = Uuid::nil();
    assert_eq!(
        error_code_str(
            &ValidatedPreviewRequest::validate(bad_rev, "preview_installation")
                .err()
                .unwrap()
        ),
        "INVALID_REQUEST"
    );

    let empty = base_request(vec![]);
    assert_eq!(
        error_code_str(
            &ValidatedPreviewRequest::validate(empty, "preview_installation")
                .err()
                .unwrap()
        ),
        "INVALID_REQUEST"
    );

    for bad_name in [
        "../escape",
        ".",
        "..",
        "world:ads",
        "CON",
        " world ",
        "world.",
    ] {
        let mut bad_world = base_request(vec![PreviewSelectionInput {
            project: mr_project("dp"),
            version: mr_version("dp1"),
            file: None,
            kind: Some(ContentKind::DataPack),
        }]);
        bad_world.datapack_world = Some(bad_name.into());
        assert_eq!(
            error_code_str(
                &ValidatedPreviewRequest::validate(bad_world, "preview_installation")
                    .err()
                    .unwrap()
            ),
            "INVALID_REQUEST",
            "expected rejection for world name {bad_name:?}"
        );
    }

    let mut dup_sources = base_request(vec![PreviewSelectionInput {
        project: mr_project("a"),
        version: mr_version("a1"),
        file: None,
        kind: None,
    }]);
    dup_sources.policy.allowed_sources = Some(vec![Source::Modrinth, Source::Modrinth]);
    assert_eq!(
        error_code_str(
            &ValidatedPreviewRequest::validate(dup_sources, "preview_installation")
                .err()
                .unwrap()
        ),
        "INVALID_REQUEST"
    );

    // SelectionDto rejects unknown fields
    let bad_selection = serde_json::from_value::<SelectionDto>(json!({
        "project": {"source": "modrinth", "id": "a"},
        "version": {"source": "modrinth", "id": "v1"},
        "file": null,
        "extra": true
    }));
    assert!(bad_selection.is_err());

    // Untrusted frontend `installed_snapshot` assertions are rejected at DTO boundary
    let forged_snapshot = serde_json::from_value::<PreviewRequest>(json!({
        "revision": Uuid::new_v4(),
        "game_version": "1.21.1",
        "loader": "fabric",
        "roots": [],
        "installed_snapshot": {
            "profile_revision": Uuid::new_v4(),
            "entries": [{
                "key": "forged",
                "filename": "forged.jar",
                "in_lockfile": true,
                "origin": "managed",
                "pin": "none"
            }]
        }
    }));
    assert!(forged_snapshot.is_err());
}

#[test]
fn preview_covers_plan_states_target_locations_and_strips_raw_metadata() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let jobs = JobManager::new();
        let service = PreviewService::new();

        let provider = Arc::new(MockProvider::new(
            Source::Modrinth,
            [
                mr_details(
                    "mod_a",
                    "a1",
                    "1.0.0",
                    ReleaseChannel::Release,
                    "1.21.1",
                    Loader::Fabric,
                    vec![mr_dep("a1", "lib_c", DependencyKind::Required)],
                ),
                mr_details(
                    "lib_c",
                    "c1",
                    "1.0.0",
                    ReleaseChannel::Release,
                    "1.21.1",
                    Loader::Fabric,
                    vec![],
                ),
                mr_details(
                    "dp_x",
                    "dp1",
                    "1.0.0",
                    ReleaseChannel::Release,
                    "1.21.1",
                    Loader::Fabric,
                    vec![],
                ),
                mr_details(
                    "bad_mod",
                    "b1",
                    "1.0.0",
                    ReleaseChannel::Release,
                    "1.20.1",
                    Loader::Forge,
                    vec![],
                ),
            ],
        ));

        // 1. Partially resolved (unknown compatibility for file metadata) + datapack world required
        let req = base_request(vec![
            PreviewSelectionInput {
                project: mr_project("mod_a"),
                version: mr_version("a1"),
                file: None,
                kind: Some(ContentKind::Mod),
            },
            PreviewSelectionInput {
                project: mr_project("dp_x"),
                version: mr_version("dp1"),
                file: None,
                kind: Some(ContentKind::DataPack),
            },
        ]);
        let plan = service
            .run_preview(req, vec![provider.clone()], vec![], None, &jobs)
            .await
            .unwrap();
        assert_eq!(plan.status, PlanStatusDto::PartiallyResolved);
        assert!(plan.datapack_world_required);
        assert!(
            plan.actions
                .iter()
                .any(|a| a.target_location.bucket == "mods")
        );
        assert!(
            plan.actions.iter().any(
                |a| a.target_location.bucket == "datapacks" && a.target_location.requires_world
            )
        );
        // Ensure raw source_metadata secrets are stripped from serialized JSON
        let serialized = serde_json::to_string(&plan).unwrap();
        assert!(!serialized.contains("internal_secret_token"));
        assert!(!serialized.contains("do-not-expose"));

        // 2. Datapack world set -> path_label resolves to saves/Survival/datapacks/
        let mut req_world = base_request(vec![PreviewSelectionInput {
            project: mr_project("dp_x"),
            version: mr_version("dp1"),
            file: None,
            kind: Some(ContentKind::DataPack),
        }]);
        req_world.datapack_world = Some("Survival".into());
        let plan_world = service
            .run_preview(req_world, vec![provider.clone()], vec![], None, &jobs)
            .await
            .unwrap();
        assert!(!plan_world.datapack_world_required);
        assert_eq!(
            plan_world.actions[0].target_location.path_label,
            "saves/Survival/datapacks/"
        );

        // 3. Blocked plan (incompatible game version / loader)
        let req_blocked = base_request(vec![PreviewSelectionInput {
            project: mr_project("bad_mod"),
            version: mr_version("b1"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        let blocked = service
            .run_preview(req_blocked, vec![provider.clone()], vec![], None, &jobs)
            .await
            .unwrap();
        assert_eq!(blocked.status, PlanStatusDto::Blocked);
        assert!(!blocked.issues.is_empty());

        jobs.shutdown().await;
    });
}

#[test]
fn preview_handles_manual_route_policy_change_and_pinned_confirmations() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let jobs = JobManager::new();
        let service = PreviewService::new();

        // CurseForge manual route file
        let cf_vid = cf_version(9001);
        let mut cf_file = make_file(
            &cf_vid,
            "restricted.jar",
            Some(4096),
            DownloadAccess::Manual {
                official_url: "https://www.curseforge.com/minecraft/mc-mods/restricted".into(),
            },
        );
        cf_file.provenance.source_metadata.insert(
            "download_access_reason".into(),
            json!("distribution_restricted"),
        );
        let cf_details = VersionDetails {
            version: Version {
                id: cf_vid.clone(),
                project: cf_project(777),
                name: Some("Restricted 1.0".into()),
                version_number: Some("1.0.0".into()),
                game_versions: Some(vec![GameVersion(key("1.21.1"))]),
                loaders: Some(vec![Loader::Fabric]),
                channel: Some(ReleaseChannel::Release),
                published_at_unix_ms: Some(10),
                provenance: Provenance::default(),
            },
            files: vec![cf_file],
            dependencies: vec![],
        };

        let mr_beta = mr_details(
            "beta_mod",
            "b2",
            "2.0.0-beta.1",
            ReleaseChannel::Beta,
            "1.21.1",
            Loader::Fabric,
            vec![],
        );
        let mr_v1 = mr_details(
            "pinned_mod",
            "p1",
            "1.0.0",
            ReleaseChannel::Release,
            "1.21.1",
            Loader::Fabric,
            vec![],
        );
        let mr_v2 = mr_details(
            "pinned_mod",
            "p2",
            "2.0.0",
            ReleaseChannel::Release,
            "1.21.1",
            Loader::Fabric,
            vec![],
        );

        let mr_v1_file_id = mr_v1.files[0].id.clone();
        let cf_provider: Arc<dyn ContentProvider> =
            Arc::new(MockProvider::new(Source::Curseforge, [cf_details]));
        let mr_provider: Arc<dyn ContentProvider> =
            Arc::new(MockProvider::new(Source::Modrinth, [mr_beta, mr_v1, mr_v2]));
        let providers = vec![mr_provider, cf_provider];

        // 1. Manual route excluded from automatic download estimate
        let manual_req = base_request(vec![PreviewSelectionInput {
            project: cf_project(777),
            version: cf_vid,
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        let manual_plan = service
            .run_preview(manual_req, providers.clone(), vec![], None, &jobs)
            .await
            .unwrap();
        assert_eq!(manual_plan.status, PlanStatusDto::PartiallyResolved);
        assert_eq!(manual_plan.download_estimate.files, 0);
        let manual_action = manual_plan
            .actions
            .iter()
            .find(|a| a.kind == "manual")
            .expect("manual action");
        assert_eq!(
            manual_action.manual_download.as_ref().unwrap().official_url,
            "https://www.curseforge.com/minecraft/mc-mods/restricted"
        );

        // 2. Policy channel exclusion (release_only rejects beta; include_beta accepts)
        let mut beta_req = base_request(vec![PreviewSelectionInput {
            project: mr_project("beta_mod"),
            version: mr_version("b2"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        let rejected_beta = service
            .run_preview(beta_req.clone(), providers.clone(), vec![], None, &jobs)
            .await
            .unwrap();
        assert_eq!(rejected_beta.status, PlanStatusDto::Blocked);
        assert!(
            rejected_beta
                .issues
                .iter()
                .any(|i| i.code == "channel_excluded")
        );

        beta_req.revision = Uuid::new_v4();
        beta_req.policy.channels = ChannelPolicyDto::IncludeBeta;
        let accepted_beta = service
            .run_preview(beta_req, providers.clone(), vec![], None, &jobs)
            .await
            .unwrap();
        assert_ne!(accepted_beta.status, PlanStatusDto::Blocked);

        // 3. Pinned file in trusted profile lockfile requires confirmation, and stale confirmation is rejected
        let temp_root = tempfile::tempdir().unwrap();
        let app_paths = crate::app_paths::AppPaths::from_root(temp_root.path()).unwrap();
        let storage = crate::storage::Storage::open(&app_paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(modhub::profiles::CreateProfileInput {
                name: "Pinned Profile".into(),
                description: String::new(),
                icon: None,
                game_version: "1.21.1".into(),
                loader: modhub::profiles::ProfileLoader::Fabric,
                loader_version: Some("0.16.4".into()),
                java_selection: None,
                jvm_memory_mb: None,
                jvm_args: vec![],
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap();
        let dirs = app_paths.verify_profile_dir(profile.id).unwrap();
        let mod_bytes = b"pinned-mod-v1-bytes";
        std::fs::write(dirs.game.join("mods/pinned_mod-1.0.0.jar"), mod_bytes).unwrap();
        let mod_sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(mod_bytes));
        let lockfile = modhub::lockfile::ProfileLockfile {
            schema_version: modhub::lockfile::LOCKFILE_SCHEMA_VERSION,
            profile_id: profile.id,
            profile_revision: profile.revision,
            game_version: profile.game_version.clone(),
            loader: profile.loader,
            loader_version: profile.loader_version.clone(),
            generated_at: "2026-12-10T10:00:00Z".into(),
            entries: vec![modhub::lockfile::LockfileEntry {
                entry_id: "pinned_mod:1.0.0".into(),
                content_kind: ContentKind::Mod,
                relative_path: "mods/pinned_mod-1.0.0.jar".into(),
                filename: "pinned_mod-1.0.0.jar".into(),
                enabled: true,
                origin: InstalledOrigin::Managed,
                pin: PinMode::Version,
                explicit: true,
                project: Some(mr_project("pinned_mod")),
                version: Some(mr_version("p1")),
                file: Some(mr_v1_file_id),
                version_number: Some("1.0.0".into()),
                size_bytes: Some(mod_bytes.len() as u64),
                hashes: modhub::lockfile::LockfileHashes {
                    sha256: Some(mod_sha256),
                    sha1: None,
                    sha512: None,
                },
                provenance: modhub::lockfile::LockfileProvenance::default(),
                installed_at: Some("2026-12-10T10:00:00Z".into()),
            }],
        };
        std::fs::write(
            dirs.root.join("lockfile.json"),
            serde_json::to_vec(&lockfile).unwrap(),
        )
        .unwrap();

        let mut pin_req = base_request(vec![PreviewSelectionInput {
            project: mr_project("pinned_mod"),
            version: mr_version("p2"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        pin_req.profile_id = Some(profile.id.as_uuid());
        let unconfirmed = service
            .run_preview(
                pin_req.clone(),
                providers.clone(),
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        assert!(unconfirmed.profile_snapshot.is_some());
        assert_eq!(unconfirmed.freshness.profile_revision, profile.revision);
        let req_conf = unconfirmed
            .actions
            .iter()
            .find(|a| a.kind == "requires_confirmation")
            .expect("requires_confirmation action");
        let token = req_conf.confirmation.as_ref().unwrap().token.clone();
        assert!(
            req_conf
                .confirmation
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"pinned_version".to_owned())
        );

        // Verify freshness passes for exact same request, fails when revision changes
        let fresh = service
            .verify_freshness(
                VerifyFreshnessRequest {
                    expected: unconfirmed.freshness.clone(),
                    request: pin_req.clone(),
                },
                &[],
                Some(&storage),
            )
            .await
            .unwrap();
        assert!(fresh.fresh);

        // Stale confirmation (different revision) is rejected!
        let mut stale_req = pin_req.clone();
        stale_req.revision = Uuid::new_v4();
        stale_req.confirmations = vec![token.clone()];
        let stale_plan = service
            .run_preview(
                stale_req.clone(),
                providers.clone(),
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        assert_eq!(stale_plan.rejected_confirmations.len(), 1);
        assert_eq!(
            stale_plan.rejected_confirmations[0].reason,
            "stale_revision"
        );

        // Freshness check detects revision mismatch
        let stale_check = service
            .verify_freshness(
                VerifyFreshnessRequest {
                    expected: unconfirmed.freshness.clone(),
                    request: stale_req,
                },
                &[],
                Some(&storage),
            )
            .await
            .unwrap();
        assert!(!stale_check.fresh);
        assert!(
            stale_check
                .reasons
                .contains(&"revision_mismatch".to_owned())
        );

        // Valid confirmation for exact revision upgrades the pinned mod
        let mut confirmed_req = pin_req;
        confirmed_req.confirmations = vec![token];
        let confirmed_plan = service
            .run_preview(
                confirmed_req,
                providers,
                vec![],
                Some(storage.clone()),
                &jobs,
            )
            .await
            .unwrap();
        assert!(confirmed_plan.rejected_confirmations.is_empty());
        assert!(confirmed_plan.actions.iter().any(|a| a.confirmed));

        storage.close().await;
        jobs.shutdown().await;
    });
}

#[test]
fn cancellation_and_partial_provider_failure_leave_filesystem_untouched() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let sentinel = temp.path().join("sentinel.txt");
        std::fs::write(&sentinel, b"untouched").unwrap();

        let jobs = JobManager::new();
        let service = Arc::new(PreviewService::new());

        let slow_provider: Arc<dyn ContentProvider> = Arc::new(
            MockProvider::new(
                Source::Modrinth,
                [mr_details(
                    "slow_mod",
                    "s1",
                    "1.0.0",
                    ReleaseChannel::Release,
                    "1.21.1",
                    Loader::Fabric,
                    vec![],
                )],
            )
            .with_delay(Duration::from_millis(250)),
        );
        let failing_cf: Arc<dyn ContentProvider> = Arc::new(MockProvider::failing(
            Source::Curseforge,
            SourceError::Unavailable,
        ));

        // 1. Cancel in-flight preview when a newer preview arrives
        let req1 = base_request(vec![PreviewSelectionInput {
            project: mr_project("slow_mod"),
            version: mr_version("s1"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        let req2 = base_request(vec![PreviewSelectionInput {
            project: mr_project("slow_mod"),
            version: mr_version("s1"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        let s1 = service.clone();
        let p1 = vec![slow_provider.clone(), failing_cf.clone()];
        let j1 = jobs.clone();
        let first = tokio::spawn(async move { s1.run_preview(req1, p1, vec![], None, &j1).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let second = service
            .run_preview(
                req2.clone(),
                vec![slow_provider.clone(), failing_cf],
                vec![],
                None,
                &jobs,
            )
            .await
            .unwrap();
        let first_res = first.await.unwrap();
        assert_eq!(
            error_code_str(&first_res.err().unwrap()),
            "PROVIDER_CANCELLED"
        );
        assert_eq!(second.revision, req2.revision);

        // 1b. Two overlapping previews with the SAME revision (e.g. confirmAction / retry)
        let same_rev = Uuid::new_v4();
        let mut r_same_1 = base_request(vec![PreviewSelectionInput {
            project: mr_project("slow_mod"),
            version: mr_version("s1"),
            file: None,
            kind: Some(ContentKind::Mod),
        }]);
        r_same_1.revision = same_rev;
        let r_same_2 = r_same_1.clone();
        let s_same = service.clone();
        let p_same = vec![slow_provider.clone()];
        let j_same = jobs.clone();
        let first_same = tokio::spawn(async move {
            s_same
                .run_preview(r_same_1, p_same, vec![], None, &j_same)
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let second_same = service
            .run_preview(r_same_2, vec![slow_provider], vec![], None, &jobs)
            .await
            .unwrap();
        let first_same_res = first_same.await.unwrap();
        assert_eq!(
            error_code_str(&first_same_res.err().unwrap()),
            "PROVIDER_CANCELLED"
        );
        assert_eq!(second_same.revision, same_rev);

        // 2. Partial provider failure: Modrinth succeeds while CurseForge is unavailable
        let ok_mr: Arc<dyn ContentProvider> = Arc::new(MockProvider::new(
            Source::Modrinth,
            [mr_details(
                "ok_mod",
                "o1",
                "1.0.0",
                ReleaseChannel::Release,
                "1.21.1",
                Loader::Fabric,
                vec![],
            )],
        ));
        let fail_cf: Arc<dyn ContentProvider> = Arc::new(MockProvider::failing(
            Source::Curseforge,
            SourceError::Unavailable,
        ));
        let mixed_req = base_request(vec![
            PreviewSelectionInput {
                project: mr_project("ok_mod"),
                version: mr_version("o1"),
                file: None,
                kind: Some(ContentKind::Mod),
            },
            PreviewSelectionInput {
                project: cf_project(404),
                version: cf_version(4040),
                file: None,
                kind: Some(ContentKind::Mod),
            },
        ]);
        let mixed = service
            .run_preview(mixed_req, vec![ok_mr, fail_cf], vec![], None, &jobs)
            .await
            .unwrap();
        assert_eq!(mixed.status, PlanStatusDto::PartiallyResolved);
        assert!(mixed.issues.iter().any(|i| i.code == "provider_error"));
        assert!(mixed.actions.iter().any(|a| a.kind == "install"));

        // Verify sentinel directory is completely untouched
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(
            PlanStatus::from_dto(mixed.status),
            PlanStatus::PartiallyResolved
        );

        jobs.shutdown().await;
    });
}

trait PlanStatusExt {
    fn from_dto(dto: PlanStatusDto) -> PlanStatus;
}

impl PlanStatusExt for PlanStatus {
    fn from_dto(dto: PlanStatusDto) -> PlanStatus {
        match dto {
            PlanStatusDto::FullyResolved => PlanStatus::FullyResolved,
            PlanStatusDto::PartiallyResolved => PlanStatus::PartiallyResolved,
            PlanStatusDto::Blocked => PlanStatus::Blocked,
        }
    }
}

#[test]
fn workspace_binds_pin_profile_snapshot_and_consumes_handle_once() {
    tauri::async_runtime::block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::app_paths::AppPaths::from_root(temp.path()).unwrap();
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(
                serde_json::from_value(
                    json!({"name":"One shot","game_version":"1.21.1","loader":"vanilla"}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let id = profile.id.as_uuid();
        let mut pack = mr_details(
            "workspace-pack",
            "pack-v1",
            "1.0",
            ReleaseChannel::Release,
            "1.21.1",
            Loader::Other("minecraft".into()),
            vec![],
        );
        pack.files[0] = make_file(
            &pack.version.id,
            "pack.zip",
            Some(1024),
            DownloadAccess::Direct {
                url: "https://cdn.modrinth.com/data/pack/pack.zip".into(),
            },
        );
        let mut request = base_request(vec![PreviewSelectionInput {
            project: pack.version.project.clone(),
            version: pack.version.id.clone(),
            file: Some(pack.files[0].id.clone()),
            kind: Some(ContentKind::ResourcePack),
        }]);
        request.loader = Loader::Other("vanilla".into());
        request.profile_id = Some(id);
        request.loader_version = None;
        request.java_version = None;
        storage.drafts().save(serde_json::from_value(json!({"profile_id":id,"draft_revision":request.revision,"game_version":"1.21.1","loader":{"other":"vanilla"},"side":"client","selections":[{"project":pack.version.project,"version":pack.version.id,"file":pack.files[0].id,"kind":"resource_pack","pin":"file"}]})).unwrap()).await.unwrap();
        let providers: Vec<Arc<dyn ContentProvider>> =
            vec![Arc::new(MockProvider::new(Source::Modrinth, [pack]))];
        let prepare = |pin| {
            execution::prepare(
                ValidatedPreviewRequest::validate(request.clone(), "preview_installation").unwrap(),
                Some(vec![pin]),
                &providers,
                &[],
                Some(&storage),
                CancellationToken::new(),
            )
        };
        assert!(prepare(PinModeDto::None).await.is_err());
        let (dto, pending) = prepare(PinModeDto::File).await.unwrap();
        assert_eq!(dto.status, PlanStatusDto::FullyResolved);
        let mut state = execution::Execution::default();
        state.publish(pending.unwrap());
        let args = |profile_id| {
            serde_json::from_value(
                json!({"profile_id":profile_id,"plan_id":dto.plan_id,"expected":dto.freshness}),
            )
            .unwrap()
        };
        assert!(
            state
                .take(args(Uuid::new_v4()), vec![], CancellationToken::new())
                .is_err()
        );
        assert!(
            state
                .take(args(id), vec![], CancellationToken::new())
                .is_ok()
        );
        assert!(
            state
                .take(args(id), vec![], CancellationToken::new())
                .is_err()
        );
        storage.close().await;
    });
}
