use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
};

use modhub::{
    install::{
        InstallTransactionState, ProfileLockReason, ProfileRecoveryStatus, RecoveryDiagnosticCode,
        RecoveryOutcomeKind,
    },
    profiles::{CloneProfileInput, DeleteProfileInput, ProfileState, UpdateProfileInput},
};

use crate::app_paths::LockfileReadBytes;

use super::*;

#[test]
fn real_process_crash_child_entrypoint() {
    let Ok(role) = std::env::var("MODHUB_CRASH_TEST_ROLE") else {
        return;
    };
    if role != "child" {
        return;
    }

    let root = PathBuf::from(std::env::var("MODHUB_CRASH_TEST_ROOT").unwrap());
    let profile_id = Uuid::parse_str(&std::env::var("MODHUB_CRASH_TEST_PROFILE").unwrap()).unwrap();
    let stage = std::env::var("MODHUB_CRASH_TEST_STAGE").unwrap();

    if matches!(
        stage.as_str(),
        "local_import_after_apply" | "local_toggle_after_lockfile_write"
    ) {
        let import = stage == "local_import_after_apply";
        let injector = Arc::new(ChildKillFaultInjector {
            target: if import {
                FaultPoint::AfterApplyBeforeOpRecord(0)
            } else {
                FaultPoint::AfterLockfileWriteBeforeStageRecord
            },
            match_any_backup: false,
        });
        run_async(async move {
            let (storage, _jobs, _downloads, engine) = setup_stack(
                &root,
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                Some(injector),
            )
            .await;
            if import {
                let revision = storage.profiles().get(profile_id).await.unwrap().revision;
                engine
                    .import_local_content(
                        ImportLocalRequest {
                            profile_id,
                            expected_revision: revision,
                            filename: "crash.jar".into(),
                            datapack_world: None,
                        },
                        make_fabric_jar("crash", "Crash", "1.0.0"),
                    )
                    .await
                    .unwrap();
            } else {
                let (_, provider) = activity_fixture();
                let providers = [provider];
                let activity = || ActivityRequest {
                    profile_id,
                    entry_key: "managed:toggle".into(),
                    enabled: false,
                };
                let preview = engine
                    .preview_content_activity(activity(), &providers, &[])
                    .await
                    .unwrap();
                assert_eq!(preview.blocked_reason, None);
                engine
                    .set_content_activity(
                        SetActivityRequest {
                            activity: activity(),
                            expected_revision: preview.profile_revision,
                            snapshot_fingerprint: preview.snapshot_fingerprint,
                        },
                        &providers,
                        &[],
                    )
                    .await
                    .unwrap();
            }
        });
        return;
    }

    if stage == "recover_during_rollback_op" || stage == "recover_before_rollforward_finalize" {
        let target_point = if stage == "recover_during_rollback_op" {
            FaultPoint::DuringRecoveryRollbackOp(1)
        } else {
            FaultPoint::BeforeRecoveryRollForwardFinalize
        };
        let injector = Arc::new(ChildKillFaultInjector {
            target: target_point,
            match_any_backup: false,
        });
        run_async(async move {
            let (_storage, _jobs, _dm, engine) = setup_stack(
                &root,
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                Some(injector),
            )
            .await;
            let _ = engine.recover_on_startup().await;
        });
        return;
    }

    let server_url = std::env::var("MODHUB_CRASH_TEST_URL").unwrap();
    let match_any_backup = stage == "after_backup_before_record";
    let target_point = match stage.as_str() {
        "after_journal_create" => FaultPoint::AfterJournalCreate,
        "after_stage_0" => FaultPoint::AfterStage(0),
        "after_backup_before_record" => FaultPoint::AfterBackupBeforeRecord(0),
        "during_apply_1" => FaultPoint::DuringApply(1),
        "after_apply_before_record_0" => FaultPoint::AfterApplyBeforeOpRecord(1),
        "after_fs_applied" => FaultPoint::AfterFsApplied,
        "after_lockfile_write_before_stage" => FaultPoint::AfterLockfileWriteBeforeStageRecord,
        "before_sqlite_commit" => FaultPoint::BeforeSqliteCommit,
        "after_sqlite_commit_before_finalize" => FaultPoint::AfterSqliteCommitBeforeFinalize,
        "after_finalize_completed" => FaultPoint::AfterFinalizeCompleted,
        other => panic!("unknown crash stage: {other}"),
    };

    let mod_f2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_e1 = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f2",
            "2.0.0",
            vec![mr_file(
                "ver-f2",
                "mod-f-2.0.0.jar",
                &mod_f2,
                format!("{server_url}/f2.jar"),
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
                &mod_e1,
                format!("{server_url}/e1.jar"),
            )],
            vec![],
        ),
    ]));

    let injector = Arc::new(ChildKillFaultInjector {
        target: target_point,
        match_any_backup,
    });
    run_async(async move {
        let (storage, _jobs, _dm, engine) = setup_stack(
            &root,
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            Some(injector),
        )
        .await;
        let (initial_plan, kinds) = plan_profile(
            &storage,
            profile_id,
            vec![Arc::clone(&provider)],
            vec![
                selection_input("proj-f", "ver-f2", "mod-f-2.0.0.jar", ContentKind::Mod),
                selection_input("proj-e", "ver-e1", "mod-e-1.0.0.jar", ContentKind::Mod),
            ],
            vec![],
            vec![],
            None,
        )
        .await;
        let req = if initial_plan.confirmation_requirements().is_empty() {
            exec_request(profile_id, initial_plan, kinds, None)
        } else {
            let tokens: Vec<_> = initial_plan
                .confirmation_requirements()
                .iter()
                .map(|r| crate::preview::ConfirmationTokenDto::from(&r.token))
                .collect();
            let confs: Vec<_> = initial_plan
                .confirmation_requirements()
                .iter()
                .map(|r| r.token.confirm())
                .collect();
            let (confirmed_plan, confirmed_kinds) = plan_profile_with_revision(
                &storage,
                initial_plan.revision(),
                profile_id,
                vec![provider],
                vec![
                    selection_input("proj-f", "ver-f2", "mod-f-2.0.0.jar", ContentKind::Mod),
                    selection_input("proj-e", "ver-e1", "mod-e-1.0.0.jar", ContentKind::Mod),
                ],
                vec![],
                tokens,
                None,
            )
            .await;
            ExecuteInstallRequest {
                profile_id,
                plan: confirmed_plan,
                context: InstallPlanContext {
                    project_kinds: confirmed_kinds,
                    confirmations: confs,
                    ..Default::default()
                },
            }
        };
        let res = engine.execute_plan(req, CancellationToken::new()).await;
        if let Err(err) = res {
            eprintln!("child execute_plan failed at stage `{stage}`: {err:?}");
        }
    });
}

struct ChildKillFaultInjector {
    target: FaultPoint,
    match_any_backup: bool,
}

impl FaultInjector for ChildKillFaultInjector {
    fn check(&self, point: FaultPoint) -> Result<(), AppError> {
        let hit = point == self.target
            || (self.match_any_backup && matches!(point, FaultPoint::AfterBackupBeforeRecord(_)));
        if hit {
            use std::io::Write;
            println!("MODHUB_CHILD_AT_FAULT_POINT");
            let _ = std::io::stdout().flush();
            // Stay blocked until parent terminates this OS process via TerminateProcess (`Child::kill`).
            loop {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(())
    }
}

fn spawn_and_kill_at_stage(
    root: &std::path::Path,
    profile_id: Uuid,
    server_url: &str,
    stage: &str,
) {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .arg("--exact")
        .arg("install_engine::tests::recovery::real_process_crash_child_entrypoint")
        .arg("--nocapture")
        .env("MODHUB_CRASH_TEST_ROLE", "child")
        .env("MODHUB_CRASH_TEST_ROOT", root)
        .env(
            "MODHUB_CRASH_TEST_PROFILE",
            profile_id.hyphenated().to_string(),
        )
        .env("MODHUB_CRASH_TEST_URL", server_url)
        .env("MODHUB_CRASH_TEST_STAGE", stage)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if line.contains("MODHUB_CHILD_AT_FAULT_POINT") {
                let _ = tx.send(());
                break;
            }
        }
    });

    if let Err(e) = rx.recv_timeout(Duration::from_secs(15)) {
        let _ = child.kill();
        let _ = child.wait();
        let mut err_buf = String::new();
        let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut err_buf);
        panic!("child did not reach fault point `{stage}`: {e}; stderr={err_buf}");
    }
    // Real OS process termination (`TerminateProcess` on Windows): no destructors, no graceful shutdown.
    child.kill().unwrap();
    let _ = child.wait();
}

#[test]
fn recovery_resolves_local_import_and_activity_crashes() {
    for (stage, import) in [
        ("local_import_after_apply", true),
        ("local_toggle_after_lockfile_write", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let profile = tauri::async_runtime::block_on(async {
            let paths = AppPaths::from_root(root.path()).unwrap();
            let storage = Storage::open(&paths).await.unwrap();
            let profile = if import {
                storage
                    .profiles()
                    .create(create_fabric_profile("Import crash"))
                    .await
                    .unwrap()
            } else {
                seed_activity_fixture(&storage, "Toggle crash").await
            };
            storage.close().await;
            profile
        });
        spawn_and_kill_at_stage(root.path(), profile.id.as_uuid(), "", stage);
        run_async(async {
            let (storage, jobs, downloads, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            engine.recover_on_startup().await.unwrap();
            let resolved = storage
                .profile_snapshots()
                .scan_profile(profile.id.as_uuid(), CancellationToken::new())
                .await
                .unwrap();
            let path = storage.paths().verify_profile_dir(profile.id).unwrap().game;
            if import {
                assert_eq!(resolved.profile.revision, profile.revision);
                assert!(!path.join("mods/crash.jar").exists());
                assert!(resolved.snapshot.entries.is_empty());
            } else {
                assert_ne!(resolved.profile.revision, profile.revision);
                assert_eq!(resolved.snapshot.entries[0].key, "managed:toggle");
                assert_eq!(
                    resolved.snapshot.entries[0].relative_path,
                    "mods/toggle.jar.disabled"
                );
                assert!(!path.join("mods/toggle.jar").exists());
                assert!(path.join("mods/toggle.jar.disabled").is_file());
            }
            engine.shutdown().await;
            downloads.begin_shutdown();
            jobs.shutdown().await;
        });
    }
}

fn seed_user_files(paths: &AppPaths, profile_id: ProfileId) {
    let dirs = paths.verify_profile_dir(profile_id).unwrap();
    std::fs::create_dir_all(dirs.game.join("saves/SurvivalWorld")).unwrap();
    std::fs::write(
        dirs.game.join("saves/SurvivalWorld/level.dat"),
        b"precious-world-data",
    )
    .unwrap();
    std::fs::write(dirs.game.join("config/user.toml"), b"user-config = true\n").unwrap();
    std::fs::write(dirs.game.join("screenshots/vista.png"), b"png-bytes").unwrap();
    std::fs::write(
        dirs.game.join("mods/manual-user.jar"),
        make_fabric_jar("manual-user", "Manual User Mod", "1.0.0"),
    )
    .unwrap();
}

fn assert_user_files_intact(paths: &AppPaths, profile_id: ProfileId) {
    let dirs = paths.verify_profile_dir(profile_id).unwrap();
    assert_eq!(
        std::fs::read(dirs.game.join("saves/SurvivalWorld/level.dat")).unwrap(),
        b"precious-world-data"
    );
    assert_eq!(
        std::fs::read(dirs.game.join("config/user.toml")).unwrap(),
        b"user-config = true\n"
    );
    assert_eq!(
        std::fs::read(dirs.game.join("screenshots/vista.png")).unwrap(),
        b"png-bytes"
    );
    assert_eq!(
        std::fs::read(dirs.game.join("mods/manual-user.jar")).unwrap(),
        make_fabric_jar("manual-user", "Manual User Mod", "1.0.0")
    );
}

#[test]
fn real_process_kill_recovery_across_critical_boundaries() {
    let mod_f1 = make_fabric_jar("mod-f", "Mod F", "1.0.0");
    let mod_f2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_e1 = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/f1.jar".into(), mod_f1.clone()),
        ("/f2.jar".into(), mod_f2.clone()),
        ("/e1.jar".into(), mod_e1.clone()),
    ]));
    let server_url = format!("http://127.0.0.1:{}", server.port);
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f1",
            "1.0.0",
            vec![mr_file(
                "ver-f1",
                "mod-f-1.0.0.jar",
                &mod_f1,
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
                &mod_f2,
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
                &mod_e1,
                server.url("/e1.jar"),
            )],
            vec![],
        ),
    ]));

    let rollback_stages = [
        "after_journal_create",
        "after_stage_0",
        "after_backup_before_record",
        "during_apply_1",
        "after_apply_before_record_0",
        "after_fs_applied",
    ];
    let rollforward_stages = [
        "after_lockfile_write_before_stage",
        "before_sqlite_commit",
        "after_sqlite_commit_before_finalize",
        "after_finalize_completed",
    ];

    for (stage, expect_rollforward) in rollback_stages
        .iter()
        .map(|s| (*s, false))
        .chain(rollforward_stages.iter().map(|s| (*s, true)))
    {
        let root = tempfile::tempdir().unwrap();
        let prov = Arc::clone(&provider);
        let mod_f1_c = mod_f1.clone();
        let mod_f2_c = mod_f2.clone();
        let mod_e1_c = mod_e1.clone();
        let srv_url = server_url.clone();

        let (profile_id, v1_rev, v1_lockfile_bytes) = tauri::async_runtime::block_on(async {
            let (storage, jobs, dm, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            let profile = storage
                .profiles()
                .create(create_fabric_profile("Real Crash"))
                .await
                .unwrap();
            seed_user_files(storage.paths(), profile.id);
            let (p1, k1) = plan_profile(
                &storage,
                profile.id.as_uuid(),
                vec![prov],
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
            let v1_lf = match storage
                .paths()
                .read_profile_lockfile_bytes(profile.id)
                .unwrap()
            {
                LockfileReadBytes::Loaded { bytes, .. } => bytes,
                other => panic!("unexpected v1 lockfile: {other:?}"),
            };
            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
            (profile.id, v1.target_revision, v1_lf)
        });

        spawn_and_kill_at_stage(root.path(), profile_id.as_uuid(), &srv_url, stage);

        // Re-open fresh Storage + DownloadManager + InstallEngine (simulating app restart) and recover!
        run_async(async move {
            let (storage, jobs, dm, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            let mut rx = engine.subscribe_recovery();
            let snap = engine.recover_on_startup().await.unwrap();
            assert!(!snap.checking_startup);

            let mut seen_statuses = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                seen_statuses.push(ev.profile.status);
            }
            assert!(seen_statuses.contains(&ProfileRecoveryStatus::CheckingIncomplete));
            assert!(seen_statuses.contains(&ProfileRecoveryStatus::Recovered));

            let after = storage.profiles().get(profile_id.as_uuid()).await.unwrap();
            assert_eq!(after.state, ProfileState::Ready, "stage `{stage}`");
            assert_user_files_intact(storage.paths(), profile_id);
            assert!(
                storage
                    .paths()
                    .list_profile_install_tx_dirs(profile_id)
                    .unwrap()
                    .is_empty(),
                "stage `{stage}` left orphan tx dirs"
            );
            assert!(
                storage
                    .install()
                    .inspect_incomplete_transactions()
                    .await
                    .unwrap()
                    .is_empty(),
                "stage `{stage}` left incomplete journal"
            );

            // Cache pins must be released to 0 after recovery!
            let leaked_pins: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM artifact_cache WHERE pin_count > 0")
                    .fetch_one(storage.pool_for_test())
                    .await
                    .unwrap();
            assert_eq!(leaked_pins, 0, "stage `{stage}` leaked cache pins");

            let mods_dir = storage
                .paths()
                .profiles_root()
                .join(profile_id.as_hyphenated())
                .join("game/mods");

            if expect_rollforward {
                assert_ne!(after.revision, v1_rev, "stage `{stage}`");
                assert!(!mods_dir.join("mod-f-1.0.0.jar").exists());
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-f-2.0.0.jar")).unwrap(),
                    mod_f2_c
                );
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-e-1.0.0.jar")).unwrap(),
                    mod_e1_c
                );
                match storage
                    .paths()
                    .read_profile_lockfile_bytes(profile_id)
                    .unwrap()
                {
                    LockfileReadBytes::Loaded { bytes, .. } => {
                        let raw = std::str::from_utf8(&bytes).unwrap();
                        let LockfileLoadOutcome::Valid(lf) = parse_lockfile_str(raw, profile_id)
                        else {
                            panic!("expected valid lockfile after rollforward");
                        };
                        assert_eq!(lf.profile_revision, after.revision);
                        assert_eq!(lf.entries.len(), 2);
                    }
                    other => panic!("unexpected lockfile after rollforward: {other:?}"),
                }
            } else {
                assert_eq!(after.revision, v1_rev, "stage `{stage}`");
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-f-1.0.0.jar")).unwrap(),
                    mod_f1_c
                );
                assert!(!mods_dir.join("mod-f-2.0.0.jar").exists());
                assert!(!mods_dir.join("mod-e-1.0.0.jar").exists());
                match storage
                    .paths()
                    .read_profile_lockfile_bytes(profile_id)
                    .unwrap()
                {
                    LockfileReadBytes::Loaded { bytes, .. } => {
                        assert_eq!(bytes, v1_lockfile_bytes, "stage `{stage}`");
                    }
                    other => panic!("unexpected lockfile after rollback: {other:?}"),
                }
            }

            // Idempotency: repeated recovery does nothing and keeps exact same revision!
            let rev_before = after.revision;
            assert!(
                engine
                    .recover_profile(profile_id.as_uuid())
                    .await
                    .unwrap()
                    .is_none()
            );
            let after2 = storage.profiles().get(profile_id.as_uuid()).await.unwrap();
            assert_eq!(after2.revision, rev_before);

            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
        });
    }

    // Crash DURING recovery itself (both rollback and roll-forward) via real process kill!
    for (initial_stage, recovery_stage, expect_rollforward) in [
        ("during_apply_1", "recover_during_rollback_op", false),
        (
            "before_sqlite_commit",
            "recover_before_rollforward_finalize",
            true,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let prov = Arc::clone(&provider);
        let mod_f1_c = mod_f1.clone();
        let mod_f2_c = mod_f2.clone();
        let mod_e1_c = mod_e1.clone();
        let srv_url = server_url.clone();

        let (profile_id, v1_rev) = tauri::async_runtime::block_on(async {
            let (storage, jobs, dm, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            let profile = storage
                .profiles()
                .create(create_fabric_profile("Crash During Recovery"))
                .await
                .unwrap();
            seed_user_files(storage.paths(), profile.id);
            let (p1, k1) = plan_profile(
                &storage,
                profile.id.as_uuid(),
                vec![prov],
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
            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
            (profile.id, v1.target_revision)
        });

        spawn_and_kill_at_stage(root.path(), profile_id.as_uuid(), &srv_url, initial_stage);
        spawn_and_kill_at_stage(root.path(), profile_id.as_uuid(), &srv_url, recovery_stage);

        run_async(async move {
            let (storage, jobs, dm, engine) = setup_stack(
                root.path(),
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            let snap = engine.recover_on_startup().await.unwrap();
            assert_eq!(snap.summary.recovered_count, 1);

            let after = storage.profiles().get(profile_id.as_uuid()).await.unwrap();
            assert_eq!(after.state, ProfileState::Ready);
            assert_user_files_intact(storage.paths(), profile_id);
            let mods_dir = storage
                .paths()
                .profiles_root()
                .join(profile_id.as_hyphenated())
                .join("game/mods");
            if expect_rollforward {
                assert_ne!(after.revision, v1_rev);
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-f-2.0.0.jar")).unwrap(),
                    mod_f2_c
                );
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-e-1.0.0.jar")).unwrap(),
                    mod_e1_c
                );
            } else {
                assert_eq!(after.revision, v1_rev);
                assert_eq!(
                    std::fs::read(mods_dir.join("mod-f-1.0.0.jar")).unwrap(),
                    mod_f1_c
                );
                assert!(!mods_dir.join("mod-f-2.0.0.jar").exists());
                assert!(!mods_dir.join("mod-e-1.0.0.jar").exists());
            }

            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
        });
    }
}

#[test]
fn recovery_handles_pre_journal_download_staging_and_cache_pins() {
    let mod_bytes = make_fabric_jar("mod-dl-crash", "DL Crash", "1.0.0");
    let root = tempfile::tempdir().unwrap();

    run_async(async {
        // Tiny 1-byte cache limit so evict_cache_if_needed evicts any unpinned entry!
        let (storage, jobs, dm, engine) =
            setup_stack(root.path(), 1, Arc::new(AppPathsDiskSpaceChecker), None).await;
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Download Crash"))
            .await
            .unwrap();
        let other_profile = storage
            .profiles()
            .create(create_fabric_profile("Healthy Profile"))
            .await
            .unwrap();

        // 1) Pre-journal orphan download .part + leaked pin_count in artifact_cache
        let orphan_dl_id = modhub::downloads::DownloadId::generate();
        let _ = storage
            .paths()
            .open_download_part_for_write(orphan_dl_id, false)
            .unwrap();
        let sha = sha256_hex(&mod_bytes);
        let cache_rel = format!("sha256/{}/{}.bin", &sha[..2], sha);
        let cache_abs = storage
            .paths()
            .artifact_cache_dir()
            .join(&sha[..2])
            .join(format!("{sha}.bin"));
        std::fs::create_dir_all(cache_abs.parent().unwrap()).unwrap();
        std::fs::write(&cache_abs, &mod_bytes).unwrap();
        sqlx::query(
            "INSERT INTO artifact_cache (sha256, size_bytes, integrity_level, source, rel_path, pin_count) \
             VALUES (?, ?, 'verified_expected_hash', 'modrinth', ?, 2)",
        )
        .bind(&sha)
        .bind(mod_bytes.len() as i64)
        .bind(&cache_rel)
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        // 2) Crashed transaction in `downloading` state with an unfinished download row
        let dl_id = modhub::downloads::DownloadId::generate();
        let job_id = Uuid::new_v4();
        let _ = storage
            .paths()
            .open_download_part_for_write(dl_id, false)
            .unwrap();
        sqlx::query(
            "INSERT INTO downloads ( \
                id, parent_job_id, kind, source, pool, priority, dedup_key, target_url, \
                filename, state, bytes_downloaded, part_rel_path \
             ) VALUES (?, ?, 'mod', 'modrinth', 'artifact', 20, 'dedup-crash', 'https://cdn.modrinth.com/a.jar', \
                'a.jar', 'downloading', 12, ?)",
        )
        .bind(dl_id.as_hyphenated())
        .bind(job_id.hyphenated().to_string())
        .bind(dl_id.part_rel_path())
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        let tx_id = modhub::install::InstallTransactionId::generate();
        sqlx::query(
            "INSERT INTO install_transactions ( \
                id, schema_version, profile_id, job_id, source_revision, target_revision, \
                source_profile_state, plan_revision, plan_fingerprint, state, commit_stage \
             ) VALUES (?, 1, ?, ?, ?, ?, 'draft', ?, ?, 'downloading', 'not_started')",
        )
        .bind(tx_id.as_hyphenated())
        .bind(profile.id.as_hyphenated())
        .bind(job_id.hyphenated().to_string())
        .bind(profile.revision.hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind("a".repeat(64))
        .execute(storage.pool_for_test())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO install_transaction_ops ( \
                tx_id, op_index, action_kind, op_state, content_kind, target_rel_path, download_id, explicit \
             ) VALUES (?, 0, 'install', 'pending', 'mod', 'mods/a.jar', ?, 1)",
        )
        .bind(tx_id.as_hyphenated())
        .bind(dl_id.as_hyphenated())
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        // While tx is incomplete, independent healthy profile is NOT blocked, whereas crashed profile IS locked!
        let locked_err = storage
            .profiles()
            .update(UpdateProfileInput {
                id: profile.id.as_uuid(),
                expected_revision: profile.revision,
                name: Some("Blocked".into()),
                description: None,
                icon: None,
                java_selection: None,
                jvm_memory_mb: None,
                jvm_args: None,
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap_err();
        assert_eq!(error_code_of(&locked_err), ErrorCode::ProfileLocked);
        assert!(
            storage
                .profiles()
                .update(UpdateProfileInput {
                    id: other_profile.id.as_uuid(),
                    expected_revision: other_profile.revision,
                    name: Some("Healthy Updated".into()),
                    description: None,
                    icon: None,
                    java_selection: None,
                    jvm_memory_mb: None,
                    jvm_args: None,
                    resolution: None,
                    account_ref: None,
                })
                .await
                .is_ok()
        );

        let _ = dm.recover_on_startup(false).await.unwrap();
        let snap = engine.recover_on_startup().await.unwrap();
        assert_eq!(snap.summary.recovered_count, 1);
        assert!(
            storage
                .paths()
                .stat_download_part(orphan_dl_id)
                .unwrap()
                .is_none()
        );
        assert!(storage.paths().stat_download_part(dl_id).unwrap().is_none());

        let dl_state: String = sqlx::query_scalar("SELECT state FROM downloads WHERE id = ?")
            .bind(dl_id.as_hyphenated())
            .fetch_one(storage.pool_for_test())
            .await
            .unwrap();
        assert_eq!(dl_state, "cancelled");

        // Cache pin reconciled to 0 and cache entry evicted under 1-byte limit!
        let cache_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM artifact_cache")
            .fetch_one(storage.pool_for_test())
            .await
            .unwrap();
        assert_eq!(cache_rows, 0);

        let tx_state: String =
            sqlx::query_scalar("SELECT state FROM install_transactions WHERE id = ?")
                .bind(tx_id.as_hyphenated())
                .fetch_one(storage.pool_for_test())
                .await
                .unwrap();
        assert_eq!(tx_state, "rolled_back");

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn recovery_protects_against_corrupt_backup_missing_staging_external_edits_and_disk_full() {
    let mod_f1 = make_fabric_jar("mod-f", "Mod F", "1.0.0");
    let mod_f2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_e1 = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let server_fe = LocalHttpServer::start_routes(BTreeMap::from([
        ("/f1.jar".into(), mod_f1.clone()),
        ("/f2.jar".into(), mod_f2.clone()),
        ("/e1.jar".into(), mod_e1.clone()),
    ]));
    let provider_fe: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f1",
            "1.0.0",
            vec![mr_file(
                "ver-f1",
                "mod-f-1.0.0.jar",
                &mod_f1,
                server_fe.url("/f1.jar"),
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
                &mod_f2,
                server_fe.url("/f2.jar"),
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
                &mod_e1,
                server_fe.url("/e1.jar"),
            )],
            vec![],
        ),
    ]));
    let seed_fe_crash = |root_path: &std::path::Path| {
        let prov = Arc::clone(&provider_fe);
        let url = format!("http://127.0.0.1:{}", server_fe.port);
        let root_buf = root_path.to_path_buf();
        tauri::async_runtime::block_on(async move {
            let (storage, jobs, dm, engine) = setup_stack(
                &root_buf,
                64 * 1024 * 1024,
                Arc::new(AppPathsDiskSpaceChecker),
                None,
            )
            .await;
            let profile = storage
                .profiles()
                .create(create_fabric_profile("FE Crash"))
                .await
                .unwrap();
            seed_user_files(storage.paths(), profile.id);
            let (p1, k1) = plan_profile(
                &storage,
                profile.id.as_uuid(),
                vec![prov],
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
            engine.shutdown().await;
            dm.begin_shutdown();
            jobs.shutdown().await;
            storage.close().await;
            spawn_and_kill_at_stage(&root_buf, profile.id.as_uuid(), &url, "after_fs_applied");
            (profile.id, v1.target_revision)
        })
    };

    // Case 1: Missing `staged/` directory during rollback -> backup/ is intact -> rollback STILL succeeds!
    let root1 = tempfile::tempdir().unwrap();
    let (pid1, v1_rev1) = seed_fe_crash(root1.path());
    run_async(async move {
        let (storage, jobs, dm, engine) = setup_stack(
            root1.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let tx_dirs = storage.paths().list_profile_install_tx_dirs(pid1).unwrap();
        assert_eq!(tx_dirs.len(), 1);
        let staged_dir = storage
            .paths()
            .profiles_root()
            .join(pid1.as_hyphenated())
            .join("meta/install")
            .join(&tx_dirs[0])
            .join("staged");
        std::fs::remove_dir_all(&staged_dir).unwrap();

        let view = engine
            .recover_profile(pid1.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view.status, ProfileRecoveryStatus::Recovered);
        assert_eq!(view.outcome, Some(RecoveryOutcomeKind::RolledBack));
        let p = storage.profiles().get(pid1.as_uuid()).await.unwrap();
        assert_eq!(p.state, ProfileState::Ready);
        assert_eq!(p.revision, v1_rev1);
        assert_user_files_intact(storage.paths(), pid1);
        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // Case 2: Corrupted backup (`0.bak` tampered) -> NeedsRepair(CorruptedFileBackup), backup & journal preserved!
    let root2 = tempfile::tempdir().unwrap();
    let (pid2, _) = seed_fe_crash(root2.path());
    run_async(async move {
        let (storage, jobs, dm, engine) = setup_stack(
            root2.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let tx_dirs = storage.paths().list_profile_install_tx_dirs(pid2).unwrap();
        let bak_rel: String = sqlx::query_scalar(
            "SELECT backup_rel_path FROM install_transaction_ops \
             WHERE backup_rel_path IS NOT NULL LIMIT 1",
        )
        .fetch_one(storage.pool_for_test())
        .await
        .unwrap();
        let bak_path = storage
            .paths()
            .profiles_root()
            .join(pid2.as_hyphenated())
            .join("meta/install")
            .join(&tx_dirs[0])
            .join(&bak_rel);
        std::fs::write(&bak_path, b"corrupted-backup-bytes").unwrap();

        let view = engine
            .recover_profile(pid2.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view.status, ProfileRecoveryStatus::NeedsRepair);
        assert!(
            view.diagnostics
                .contains(&RecoveryDiagnosticCode::CorruptedFileBackup)
        );
        assert_eq!(view.lock_reason, Some(ProfileLockReason::NeedsRepair));
        // Journal, backup dir, and user files remain preserved!
        assert!(bak_path.exists());
        assert!(
            !storage
                .install()
                .inspect_incomplete_for_profile(pid2)
                .await
                .unwrap()
                .is_empty()
        );
        assert_user_files_intact(storage.paths(), pid2);
        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // Case 3: External modification of target file after crash -> NeedsRepair(ExternalFileModification), NEVER deleted!
    let root3 = tempfile::tempdir().unwrap();
    let (pid3, _) = seed_fe_crash(root3.path());
    run_async(async move {
        let (storage, jobs, dm, engine) = setup_stack(
            root3.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let ext_file = storage
            .paths()
            .profiles_root()
            .join(pid3.as_hyphenated())
            .join("game/mods/mod-f-2.0.0.jar");
        std::fs::write(&ext_file, b"user-modified-after-crash").unwrap();

        let view = engine
            .recover_profile(pid3.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view.status, ProfileRecoveryStatus::NeedsRepair);
        assert!(
            view.diagnostics
                .contains(&RecoveryDiagnosticCode::ExternalFileModification)
        );
        assert_eq!(
            std::fs::read(&ext_file).unwrap(),
            b"user-modified-after-crash"
        );
        assert_user_files_intact(storage.paths(), pid3);
        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });

    // Case 4: Insufficient disk space during rollback -> NeedsRepair(InsufficientDiskSpace),
    // then freeing space allows repeated recovery to succeed cleanly!
    let root4 = tempfile::tempdir().unwrap();
    let (pid4, v1_rev4) = seed_fe_crash(root4.path());
    run_async(async move {
        let avail = Arc::new(AtomicU64::new(0));
        let disk = Arc::new(FixedDiskSpace(Arc::clone(&avail)));
        let (storage, jobs, dm, engine) =
            setup_stack(root4.path(), 64 * 1024 * 1024, disk, None).await;

        let view1 = engine
            .recover_profile(pid4.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view1.status, ProfileRecoveryStatus::NeedsRepair);
        assert!(
            view1
                .diagnostics
                .contains(&RecoveryDiagnosticCode::InsufficientDiskSpace)
        );
        // Backups preserved while disk full!
        assert_eq!(
            storage
                .paths()
                .list_profile_install_tx_dirs(pid4)
                .unwrap()
                .len(),
            1
        );

        // Free up disk space and re-run recovery!
        avail.store(64 * 1024 * 1024, Ordering::Release);
        let view2 = engine
            .recover_profile(pid4.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view2.status, ProfileRecoveryStatus::Recovered);
        assert_eq!(view2.outcome, Some(RecoveryOutcomeKind::RolledBack));
        let after = storage.profiles().get(pid4.as_uuid()).await.unwrap();
        assert_eq!(after.state, ProfileState::Ready);
        assert_eq!(after.revision, v1_rev4);
        assert_user_files_intact(storage.paths(), pid4);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn recovery_handles_corrupted_and_unsupported_journals_ntfs_junction_and_profile_isolation() {
    let mod_f1 = make_fabric_jar("mod-f", "Mod F", "1.0.0");
    let mod_f2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_e1 = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/f1.jar".into(), mod_f1.clone()),
        ("/f2.jar".into(), mod_f2.clone()),
        ("/e1.jar".into(), mod_e1.clone()),
    ]));
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f1",
            "1.0.0",
            vec![mr_file(
                "ver-f1",
                "mod-f-1.0.0.jar",
                &mod_f1,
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
                &mod_f2,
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
                &mod_e1,
                server.url("/e1.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_secret = outside.path().join("outside-secret.txt");
    std::fs::write(&outside_secret, b"must-not-be-touched").unwrap();

    // Seed profile C (recoverable crash) first via child kill
    let srv_url = format!("http://127.0.0.1:{}", server.port);
    let (p_recover_id, p_recover_rev) = tauri::async_runtime::block_on(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let pc = storage
            .profiles()
            .create(create_fabric_profile("Recoverable C"))
            .await
            .unwrap();
        let (p1, k1) = plan_profile(
            &storage,
            pc.id.as_uuid(),
            vec![Arc::clone(&provider)],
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
                exec_request(pc.id.as_uuid(), p1, k1, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
        spawn_and_kill_at_stage(root.path(), pc.id.as_uuid(), &srv_url, "during_apply_1");
        (pc.id, v1.target_revision)
    });

    run_async(async move {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;

        let pa = storage
            .profiles()
            .create(create_fabric_profile("Unsupported Journal A"))
            .await
            .unwrap();
        let pb = storage
            .profiles()
            .create(create_fabric_profile("Corrupted Journal B"))
            .await
            .unwrap();
        let pd = storage
            .profiles()
            .create(create_fabric_profile("Junction D"))
            .await
            .unwrap();
        let pe = storage
            .profiles()
            .create(create_fabric_profile("Healthy Independent E"))
            .await
            .unwrap();

        {
            let mut conn = storage.pool_for_test().acquire().await.unwrap();
            sqlx::query("PRAGMA ignore_check_constraints = ON")
                .execute(&mut *conn)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO install_transactions ( \
                    id, schema_version, profile_id, source_revision, target_revision, \
                    source_profile_state, plan_revision, plan_fingerprint, state, commit_stage \
                 ) VALUES (?, 99, ?, ?, ?, 'ready', ?, ?, 'committing', 'lockfile_committed')",
            )
            .bind(Uuid::new_v4().hyphenated().to_string())
            .bind(pa.id.as_hyphenated())
            .bind(pa.revision.hyphenated().to_string())
            .bind(Uuid::new_v4().hyphenated().to_string())
            .bind(Uuid::new_v4().hyphenated().to_string())
            .bind("f".repeat(64))
            .execute(&mut *conn)
            .await
            .unwrap();
            sqlx::query("PRAGMA ignore_check_constraints = OFF")
                .execute(&mut *conn)
                .await
                .unwrap();
        }

        // Profile B: journal row with 0 ops (corrupted)
        sqlx::query(
            "INSERT INTO install_transactions ( \
                id, schema_version, profile_id, source_revision, target_revision, \
                source_profile_state, plan_revision, plan_fingerprint, state, commit_stage \
             ) VALUES (?, 1, ?, ?, ?, 'ready', ?, ?, 'applying', 'not_started')",
        )
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(pb.id.as_hyphenated())
        .bind(pb.revision.hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind("b".repeat(64))
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        // Profile D: Windows NTFS junction in `game/mods` + pending journal row
        let pd_mods = storage
            .paths()
            .profiles_root()
            .join(pd.id.as_hyphenated())
            .join("game")
            .join("mods");
        std::fs::remove_dir_all(&pd_mods).unwrap();
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                pd_mods.to_str().unwrap(),
                outside.path().to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let tx_d = modhub::install::InstallTransactionId::generate();
        sqlx::query(
            "INSERT INTO install_transactions ( \
                id, schema_version, profile_id, source_revision, target_revision, \
                source_profile_state, plan_revision, plan_fingerprint, state, commit_stage \
             ) VALUES (?, 1, ?, ?, ?, 'ready', ?, ?, 'applying', 'not_started')",
        )
        .bind(tx_d.as_hyphenated())
        .bind(pd.id.as_hyphenated())
        .bind(pd.revision.hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind("d".repeat(64))
        .execute(storage.pool_for_test())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO install_transaction_ops ( \
                tx_id, op_index, action_kind, op_state, content_kind, target_rel_path, explicit \
             ) VALUES (?, 0, 'install', 'staged', 'mod', 'mods/outside-secret.txt', 1)",
        )
        .bind(tx_d.as_hyphenated())
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        // Startup recovery handles all 4 affected profiles independently!
        let snap = engine.recover_on_startup().await.unwrap();
        assert_eq!(snap.summary.needs_repair_count, 3);
        assert_eq!(snap.summary.recovered_count, 1);

        assert_eq!(
            storage.profiles().get(pa.id.as_uuid()).await.unwrap().state,
            ProfileState::NeedsRepair
        );
        assert_eq!(
            storage.profiles().get(pb.id.as_uuid()).await.unwrap().state,
            ProfileState::NeedsRepair
        );
        assert_eq!(
            storage.profiles().get(pd.id.as_uuid()).await.unwrap().state,
            ProfileState::NeedsRepair
        );
        // Outside secret through junction MUST NOT be touched or deleted!
        assert_eq!(
            std::fs::read(&outside_secret).unwrap(),
            b"must-not-be-touched"
        );

        // Profile C recovered cleanly despite A/B/D failures!
        let pc_after = storage
            .profiles()
            .get(p_recover_id.as_uuid())
            .await
            .unwrap();
        assert_eq!(pc_after.state, ProfileState::Ready);
        assert_eq!(pc_after.revision, p_recover_rev);

        // Unresolved `needs_repair` transaction blocks revision-bumping update/archive/clone,
        // while requiring separate confirmation for deletion of recovery data.
        let pf = storage
            .profiles()
            .create(create_fabric_profile("Repair Guard F"))
            .await
            .unwrap();
        let tx_f = modhub::install::InstallTransactionId::generate();
        sqlx::query(
            "INSERT INTO install_transactions ( \
                id, schema_version, profile_id, source_revision, target_revision, \
                source_profile_state, plan_revision, plan_fingerprint, state, commit_stage \
             ) VALUES (?, 1, ?, ?, ?, 'ready', ?, ?, 'needs_repair', 'lockfile_committed')",
        )
        .bind(tx_f.as_hyphenated())
        .bind(pf.id.as_hyphenated())
        .bind(pf.revision.hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind("e".repeat(64))
        .execute(storage.pool_for_test())
        .await
        .unwrap();
        assert_eq!(
            error_code_of(
                &storage
                    .profiles()
                    .update(UpdateProfileInput {
                        id: pf.id.as_uuid(),
                        expected_revision: pf.revision,
                        name: Some("Mutated".into()),
                        description: None,
                        icon: None,
                        java_selection: None,
                        jvm_memory_mb: None,
                        jvm_args: None,
                        resolution: None,
                        account_ref: None,
                    })
                    .await
                    .unwrap_err()
            ),
            ErrorCode::ProfileNeedsRepair
        );
        assert_eq!(
            error_code_of(
                &storage
                    .profiles()
                    .clone_profile(CloneProfileInput {
                        source_id: pf.id.as_uuid(),
                        expected_revision: pf.revision,
                        name: "Cloned Broken".into(),
                        copy_worlds: false,
                        copy_config: false,
                        copy_screenshots: false,
                    })
                    .await
                    .unwrap_err()
            ),
            ErrorCode::ProfileNeedsRepair
        );
        let deletion = DeleteProfileInput {
            id: pf.id.as_uuid(),
            expected_revision: pf.revision,
            confirm: true,
        };
        assert_eq!(
            error_code_of(
                &storage
                    .profiles()
                    .delete_profile(deletion.clone())
                    .await
                    .unwrap_err()
            ),
            ErrorCode::ProfileNeedsRepair
        );
        assert!(
            storage
                .profiles()
                .delete_profile_with_recovery_confirmation(deletion, true)
                .await
                .is_ok()
        );

        // Healthy Profile E can install/clone/update freely without being blocked!
        let (pe_plan, pe_kinds) = plan_profile(
            &storage,
            pe.id.as_uuid(),
            vec![provider],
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
        let pe_view = engine
            .execute_plan(
                exec_request(pe.id.as_uuid(), pe_plan, pe_kinds, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(pe_view.state, InstallTransactionState::Completed);

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn recovery_enforces_locks_and_triggers_on_profile_open_ipc() {
    let mod_f1 = make_fabric_jar("mod-f", "Mod F", "1.0.0");
    let mod_f2 = make_fabric_jar("mod-f", "Mod F", "2.0.0");
    let mod_e1 = make_fabric_jar("mod-e", "Mod E", "1.0.0");
    let server = LocalHttpServer::start_routes(BTreeMap::from([
        ("/f1.jar".into(), mod_f1.clone()),
        ("/f2.jar".into(), mod_f2.clone()),
        ("/e1.jar".into(), mod_e1.clone()),
    ]));
    let provider: Arc<dyn ContentProvider> = Arc::new(StubProvider::modrinth(vec![
        mr_version_details(
            "proj-f",
            "ver-f1",
            "1.0.0",
            vec![mr_file(
                "ver-f1",
                "mod-f-1.0.0.jar",
                &mod_f1,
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
                &mod_f2,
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
                &mod_e1,
                server.url("/e1.jar"),
            )],
            vec![],
        ),
    ]));

    let root = tempfile::tempdir().unwrap();
    let srv_url = format!("http://127.0.0.1:{}", server.port);
    let (profile_id, v1_rev) = tauri::async_runtime::block_on(async {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;
        let p = storage
            .profiles()
            .create(create_fabric_profile("IPC Open Recover"))
            .await
            .unwrap();
        let (p1, k1) = plan_profile(
            &storage,
            p.id.as_uuid(),
            vec![provider],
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
                exec_request(p.id.as_uuid(), p1, k1, None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
        spawn_and_kill_at_stage(root.path(), p.id.as_uuid(), &srv_url, "during_apply_1");
        (p.id, v1.target_revision)
    });

    // Open storage WITHOUT running startup recovery yet: verify conflicting ops are blocked,
    // and opening the profile via Tauri IPC `get_profile` automatically recovers it!
    run_async(async move {
        let (storage, jobs, dm, engine) = setup_stack(
            root.path(),
            64 * 1024 * 1024,
            Arc::new(AppPathsDiskSpaceChecker),
            None,
        )
        .await;

        let before = storage.profiles().get(profile_id.as_uuid()).await.unwrap();
        assert_eq!(before.state, ProfileState::Installing);

        // Clone, update, and delete are all blocked while `Installing` / incomplete!
        assert_eq!(
            error_code_of(
                &storage
                    .profiles()
                    .clone_profile(CloneProfileInput {
                        source_id: profile_id.as_uuid(),
                        expected_revision: before.revision,
                        name: "Denied Clone".into(),
                        copy_worlds: false,
                        copy_config: false,
                        copy_screenshots: false,
                    })
                    .await
                    .unwrap_err()
            ),
            ErrorCode::ProfileLocked
        );
        assert_eq!(
            error_code_of(
                &storage
                    .profiles()
                    .delete_profile(DeleteProfileInput {
                        id: profile_id.as_uuid(),
                        expected_revision: before.revision,
                        confirm: true,
                    })
                    .await
                    .unwrap_err()
            ),
            ErrorCode::ProfileLocked
        );

        // Invoke Tauri IPC `get_profile` with InstallEngineState managed -> automatically recovers!
        use tauri::Manager;
        use tauri::ipc::{CallbackFn, InvokeBody};
        use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder};
        use tauri::webview::InvokeRequest;
        use tauri::{WebviewUrl, WebviewWindowBuilder};

        let app = crate::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage::<crate::StorageState>(Ok(storage.clone()));
        app.manage::<crate::DownloadManagerState>(Some(dm.clone()));
        app.manage::<crate::InstallEngineState>(Some(engine.clone()));
        app.manage(crate::preview::PreviewService::new());
        let main = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .data_directory(root.path().join("webview-main"))
            .build()
            .unwrap();
        let req = InvokeRequest {
            cmd: "get_profile".into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(target_os = "windows") {
                "http://tauri.localhost".parse().unwrap()
            } else {
                "tauri://localhost".parse().unwrap()
            },
            body: InvokeBody::Json(serde_json::json!({ "id": profile_id.as_uuid() })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        };
        let fetched: serde_json::Value =
            get_ipc_response(&main, req).unwrap().deserialize().unwrap();
        assert_eq!(fetched["state"], "ready");
        assert_eq!(fetched["revision"], v1_rev.hyphenated().to_string());

        engine.shutdown().await;
        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}
