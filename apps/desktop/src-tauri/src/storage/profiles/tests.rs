use modhub::profiles::{
    CloneProfileInput, CreateProfileInput, DeleteProfileInput, ProfileLoader, ProfileState,
    UpdateProfileInput, WindowResolution,
};
use tauri::async_runtime::block_on;
use uuid::Uuid;

use crate::app_paths::AppPaths;
use crate::storage::Storage;

fn error_code(err: &crate::error::AppError) -> String {
    serde_json::to_value(err).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn fixture() -> (tempfile::TempDir, AppPaths) {
    let dir = tempfile::Builder::new()
        .prefix("modhub-profiles-")
        .tempdir()
        .unwrap();
    let paths = AppPaths::from_root(dir.path()).unwrap();
    (dir, paths)
}

fn fabric_input(name: &str) -> CreateProfileInput {
    CreateProfileInput {
        name: name.into(),
        description: "Fabric survival pack".into(),
        icon: Some("grass".into()),
        game_version: "1.21.1".into(),
        loader: ProfileLoader::Fabric,
        loader_version: Some("0.16.4".into()),
        java_selection: Some("21".into()),
        jvm_memory_mb: Some(4096),
        jvm_args: vec!["-XX:+UseG1GC".into()],
        resolution: Some(WindowResolution {
            width: 1280,
            height: 720,
        }),
        account_ref: Some("acct-1".into()),
    }
}

#[test]
fn two_profiles_are_isolated_and_persisted_across_restart() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let fabric = storage
            .profiles()
            .create(fabric_input("Fabric Pack"))
            .await
            .unwrap();
        let forge = storage
            .profiles()
            .create(CreateProfileInput {
                name: "Forge Pack".into(),
                description: String::new(),
                icon: None,
                game_version: "1.20.1".into(),
                loader: ProfileLoader::Forge,
                loader_version: Some("47.3.0".into()),
                java_selection: None,
                jvm_memory_mb: None,
                jvm_args: vec![],
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap();

        assert_ne!(fabric.id, forge.id);
        assert_eq!(fabric.state, ProfileState::Draft);
        assert_eq!(forge.state, ProfileState::Draft);

        let fabric_dirs = paths.verify_profile_dir(fabric.id).unwrap();
        let forge_dirs = paths.verify_profile_dir(forge.id).unwrap();
        assert_ne!(fabric_dirs.root, forge_dirs.root);

        // Write into Fabric profile's mods dir and verify Forge profile is untouched (PROF-01)
        std::fs::write(fabric_dirs.game.join("mods/sodium.jar"), b"fabric-mod").unwrap();
        assert!(!forge_dirs.game.join("mods/sodium.jar").exists());

        storage.close().await;

        // Reopen DB and confirm both profiles and their metadata survived restart
        let reopened = Storage::open(&paths).await.unwrap();
        let listed = reopened.profiles().list(false).await.unwrap();
        assert_eq!(listed.len(), 2);
        let fetched = reopened.profiles().get(fabric.id.as_uuid()).await.unwrap();
        assert_eq!(fetched.name, "Fabric Pack");
        assert_eq!(fetched.jvm_args, vec!["-XX:+UseG1GC"]);
        assert_eq!(
            fetched.resolution,
            Some(WindowResolution {
                width: 1280,
                height: 720
            })
        );

        // Deleting Fabric profile removes ONLY its directory and keeps Forge & DB intact
        let deleted = reopened
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: fabric.id.as_uuid(),
                expected_revision: fabric.revision,
                confirm: true,
            })
            .await
            .unwrap();
        assert_eq!(deleted.id, fabric.id);
        assert!(!fabric_dirs.root.exists());
        assert!(forge_dirs.root.exists());
        assert!(paths.database().exists());
        assert_eq!(reopened.profiles().list(true).await.unwrap().len(), 1);
        reopened.close().await;
    });
}

#[test]
fn lifecycle_locks_busy_profile_and_enforces_revision_optimistic_concurrency() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let created = storage
            .profiles()
            .create(fabric_input("Main"))
            .await
            .unwrap();

        // Stale revision fails with PROFILE_REVISION_MISMATCH
        let stale_err = storage
            .profiles()
            .update(UpdateProfileInput {
                id: created.id.as_uuid(),
                expected_revision: Uuid::new_v4(),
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
            .unwrap_err();
        assert_eq!(error_code(&stale_err), "PROFILE_REVISION_MISMATCH");

        // Valid metadata update rotates revision
        let updated = storage
            .profiles()
            .update(UpdateProfileInput {
                id: created.id.as_uuid(),
                expected_revision: created.revision,
                name: Some("Main Updated".into()),
                description: Some("Updated desc".into()),
                icon: Some(None),
                java_selection: None,
                jvm_memory_mb: Some(Some(6144)),
                jvm_args: None,
                resolution: Some(None),
                account_ref: None,
            })
            .await
            .unwrap();
        assert_ne!(updated.revision, created.revision);
        assert_eq!(updated.name, "Main Updated");
        assert_eq!(updated.icon, None);
        assert_eq!(updated.jvm_memory_mb, Some(6144));
        assert_eq!(updated.resolution, None);

        // Transition Draft -> Ready -> Running (PROF-03)
        let ready = storage
            .profiles()
            .transition_state(
                updated.id.as_uuid(),
                updated.revision,
                ProfileState::Ready,
                "verify_ready",
            )
            .await
            .unwrap();
        let running = storage
            .profiles()
            .transition_state(
                ready.id.as_uuid(),
                ready.revision,
                ProfileState::Running,
                "launch_game",
            )
            .await
            .unwrap();
        assert_eq!(running.state, ProfileState::Running);

        // While Running: update, clone, archive, and delete are all blocked with PROFILE_LOCKED
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .update(UpdateProfileInput {
                        id: running.id.as_uuid(),
                        expected_revision: running.revision,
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
                    .unwrap_err()
            ),
            "PROFILE_LOCKED"
        );
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .clone_profile(CloneProfileInput {
                        source_id: running.id.as_uuid(),
                        expected_revision: running.revision,
                        name: "Clone Blocked".into(),
                        ..Default::default()
                    })
                    .await
                    .unwrap_err()
            ),
            "PROFILE_LOCKED"
        );
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .transition_state(
                        running.id.as_uuid(),
                        running.revision,
                        ProfileState::Archived,
                        "archive_profile"
                    )
                    .await
                    .unwrap_err()
            ),
            "PROFILE_LOCKED"
        );
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .delete_profile(DeleteProfileInput {
                        id: running.id.as_uuid(),
                        expected_revision: running.revision,
                        confirm: true,
                    })
                    .await
                    .unwrap_err()
            ),
            "PROFILE_LOCKED"
        );

        // Return Running -> Ready -> Archived -> Draft (Archived cannot jump to Ready!)
        let back_ready = storage
            .profiles()
            .transition_state(
                running.id.as_uuid(),
                running.revision,
                ProfileState::Ready,
                "game_exited",
            )
            .await
            .unwrap();
        let archived = storage
            .profiles()
            .transition_state(
                back_ready.id.as_uuid(),
                back_ready.revision,
                ProfileState::Archived,
                "archive_profile",
            )
            .await
            .unwrap();
        assert_eq!(storage.profiles().list(false).await.unwrap().len(), 0);
        assert_eq!(storage.profiles().list(true).await.unwrap().len(), 1);
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .transition_state(
                        archived.id.as_uuid(),
                        archived.revision,
                        ProfileState::Ready,
                        "illegal_restore"
                    )
                    .await
                    .unwrap_err()
            ),
            "PROFILE_INVALID_STATE"
        );
        let restored = storage
            .profiles()
            .transition_state(
                archived.id.as_uuid(),
                archived.revision,
                ProfileState::Draft,
                "restore_profile",
            )
            .await
            .unwrap();
        assert_eq!(restored.state, ProfileState::Draft);

        // Delete requires confirm: true
        assert_eq!(
            error_code(
                &storage
                    .profiles()
                    .delete_profile(DeleteProfileInput {
                        id: restored.id.as_uuid(),
                        expected_revision: restored.revision,
                        confirm: false,
                    })
                    .await
                    .unwrap_err()
            ),
            "INVALID_REQUEST"
        );

        storage.close().await;
    });
}

#[test]
fn clone_requires_revision_and_rejects_concurrent_and_stale_edits_without_residue() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profiles = storage.profiles();
        let source = profiles.create(fabric_input("Source")).await.unwrap();
        let dirs = paths.verify_profile_dir(source.id).unwrap();
        let config = dirs.game.join("config/mod.toml");
        std::fs::write(&config, b"original").unwrap();
        let mut json = serde_json::json!({
            "source_id": source.id.as_uuid(), "name": "Copy", "copy_config": true
        });
        assert!(serde_json::from_value::<CloneProfileInput>(json.clone()).is_err());
        json["expected_revision"] = serde_json::json!(source.revision);
        let request: CloneProfileInput = serde_json::from_value(json).unwrap();

        // Hold the writer so update takes the source lock but cannot commit yet.
        let writer = storage
            .pool_for_test()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        let patch = serde_json::from_value(serde_json::json!({
            "id": source.id.as_uuid(), "expected_revision": source.revision, "name": "Edited"
        }))
        .unwrap();
        let mut update = std::pin::pin!(profiles.update(patch));
        std::future::poll_fn(|cx| {
            assert!(update.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        let locked = profiles.clone_profile(request.clone()).await.unwrap_err();
        assert_eq!(error_code(&locked), "PROFILE_LOCKED");
        writer.rollback().await.unwrap();
        let edited = update.await.unwrap();
        assert_ne!(source.revision, edited.revision);
        let stale = profiles.clone_profile(request.clone()).await.unwrap_err();
        assert_eq!(error_code(&stale), "PROFILE_REVISION_MISMATCH");

        // Force a failure after copying, at publication in SQLite.
        sqlx::query("CREATE TRIGGER reject_copy BEFORE INSERT ON profiles BEGIN SELECT RAISE(ABORT, 'test'); END")
            .execute(storage.pool_for_test()).await.unwrap();
        let failed = profiles
            .clone_profile(CloneProfileInput {
                expected_revision: edited.revision,
                ..request
            })
            .await
            .unwrap_err();
        assert_eq!(error_code(&failed), "PROFILE_STORAGE_FAILED");
        assert_eq!(profiles.list(true).await.unwrap().len(), 1);
        assert_eq!(
            std::fs::read_dir(dirs.root.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        assert_eq!(std::fs::read(config).unwrap(), b"original");
        assert_eq!(
            profiles.get(source.id.as_uuid()).await.unwrap().revision,
            edited.revision
        );
        storage.close().await;
    });
}

#[test]
fn clone_rejects_repair_state_even_without_a_pending_install_journal() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profiles = storage.profiles();
        let mut source = profiles.create(fabric_input("Repair")).await.unwrap();
        for state in [ProfileState::Ready, ProfileState::NeedsRepair] {
            source = profiles
                .transition_state(source.id.as_uuid(), source.revision, state, "test")
                .await
                .unwrap();
        }
        let error = profiles
            .clone_profile(CloneProfileInput {
                source_id: source.id.as_uuid(),
                expected_revision: source.revision,
                name: "Rejected".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), "PROFILE_NEEDS_REPAIR");
        assert_eq!(profiles.list(true).await.unwrap().len(), 1);
        storage.close().await;
    });
}

#[test]
fn clone_respects_explicit_copy_flags_and_never_modifies_original() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let original = storage
            .profiles()
            .create(fabric_input("Original"))
            .await
            .unwrap();
        let orig_dirs = paths.verify_profile_dir(original.id).unwrap();
        std::fs::create_dir_all(orig_dirs.game.join("saves/MyWorld")).unwrap();
        std::fs::write(orig_dirs.game.join("saves/MyWorld/level.dat"), b"world-v1").unwrap();
        std::fs::write(orig_dirs.game.join("config/mod.toml"), b"cfg=true").unwrap();
        std::fs::write(orig_dirs.game.join("screenshots/s1.png"), b"png").unwrap();

        // 1. Default clone copies NONE of worlds/config/screenshots
        let minimal_clone = storage
            .profiles()
            .clone_profile(CloneProfileInput {
                source_id: original.id.as_uuid(),
                expected_revision: original.revision,
                name: "Minimal Clone".into(),
                copy_worlds: false,
                copy_config: false,
                copy_screenshots: false,
            })
            .await
            .unwrap();
        let min_dirs = paths.verify_profile_dir(minimal_clone.id).unwrap();
        assert!(!min_dirs.game.join("saves/MyWorld/level.dat").exists());
        assert!(!min_dirs.game.join("config/mod.toml").exists());
        assert!(!min_dirs.game.join("screenshots/s1.png").exists());

        // 2. Selective clone copies worlds & config, skips screenshots (PROF-04)
        let selective_clone = storage
            .profiles()
            .clone_profile(CloneProfileInput {
                source_id: original.id.as_uuid(),
                expected_revision: original.revision,
                name: "Selective Clone".into(),
                copy_worlds: true,
                copy_config: true,
                copy_screenshots: false,
            })
            .await
            .unwrap();
        assert_eq!(selective_clone.state, ProfileState::Draft);
        assert_eq!(selective_clone.playtime_seconds, 0);
        let sel_dirs = paths.verify_profile_dir(selective_clone.id).unwrap();
        assert_eq!(
            std::fs::read(sel_dirs.game.join("saves/MyWorld/level.dat")).unwrap(),
            b"world-v1"
        );
        assert_eq!(
            std::fs::read(sel_dirs.game.join("config/mod.toml")).unwrap(),
            b"cfg=true"
        );
        assert!(!sel_dirs.game.join("screenshots/s1.png").exists());

        // Mutating cloned world file never touches original
        std::fs::write(sel_dirs.game.join("saves/MyWorld/level.dat"), b"world-v2").unwrap();
        assert_eq!(
            std::fs::read(orig_dirs.game.join("saves/MyWorld/level.dat")).unwrap(),
            b"world-v1"
        );
        let orig_reloaded = storage.profiles().get(original.id.as_uuid()).await.unwrap();
        assert_eq!(orig_reloaded.revision, original.revision);

        storage.close().await;
    });
}

#[test]
fn sqlite_check_constraints_reject_corrupt_rows() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        // Vanilla with non-null loader_version must fail CHECK constraint
        let bad_vanilla = sqlx::query(
            "INSERT INTO profiles (id, name, game_version, loader_family, loader_version, state, revision) \
             VALUES (?, 'Bad', '1.21.1', 'vanilla', '0.1.0', 'draft', ?)",
        )
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .execute(&storage.pool)
        .await;
        assert!(bad_vanilla.is_err());

        // Half-specified resolution (width without height) must fail CHECK constraint
        let bad_res = sqlx::query(
            "INSERT INTO profiles (id, name, game_version, loader_family, resolution_width, state, revision) \
             VALUES (?, 'BadRes', '1.21.1', 'fabric', 1280, 'draft', ?)",
        )
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .execute(&storage.pool)
        .await;
        assert!(bad_res.is_err());

        storage.close().await;
    });
}

#[cfg(windows)]
fn create_junction(link: &std::path::Path, target: &std::path::Path) {
    let script = "$ErrorActionPreference='Stop'; $null=New-Item -ItemType Junction -Path $env:MODHUB_LINK -Target $env:MODHUB_TARGET";
    let status = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("MODHUB_LINK", link)
        .env("MODHUB_TARGET", target)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(unix)]
fn create_junction(link: &std::path::Path, target: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn symlink_or_junction_escapes_are_refused_on_clone_and_delete() {
    let (_root, paths) = fixture();
    let outside = tempfile::tempdir().unwrap();
    let outside_secret = outside.path().join("do-not-touch.txt");
    std::fs::write(&outside_secret, b"external-data").unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();

        // Case 1: Nested junction inside saves/ is refused on clone and NOT traversed on delete
        let p1 = storage
            .profiles()
            .create(fabric_input("Nested Junction"))
            .await
            .unwrap();
        let p1_dirs = paths.verify_profile_dir(p1.id).unwrap();
        let nested_link = p1_dirs.game.join("saves/linked_world");
        create_junction(&nested_link, outside.path());

        let clone_err = storage
            .profiles()
            .clone_profile(CloneProfileInput {
                source_id: p1.id.as_uuid(),
                expected_revision: p1.revision,
                name: "Must Fail".into(),
                copy_worlds: true,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error_code(&clone_err), "PATH_INVALID");
        assert_eq!(
            std::fs::read_dir(p1_dirs.root.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        // No leaked clone row in DB
        assert_eq!(storage.profiles().list(true).await.unwrap().len(), 1);

        // Delete removes the profile + link entry WITHOUT deleting outside_secret!
        storage
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: p1.id.as_uuid(),
                expected_revision: p1.revision,
                confirm: true,
            })
            .await
            .unwrap();
        assert!(outside_secret.exists());
        assert_eq!(std::fs::read(&outside_secret).unwrap(), b"external-data");

        // Case 2: Profile root replaced with a junction to outside dir -> delete REFUSES with PATH_INVALID
        let p2 = storage
            .profiles()
            .create(fabric_input("Root Junction"))
            .await
            .unwrap();
        let p2_root = paths.profiles_root().join(p2.id.as_hyphenated());
        std::fs::remove_dir_all(&p2_root).unwrap();
        create_junction(&p2_root, outside.path());

        let del_err = storage
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: p2.id.as_uuid(),
                expected_revision: p2.revision,
                confirm: true,
            })
            .await
            .unwrap_err();
        assert_eq!(error_code(&del_err), "PATH_INVALID");
        assert!(outside_secret.exists());
        // Clean up junction and verify retry with original expected_revision succeeds cleanly!
        std::fs::remove_dir(&p2_root).unwrap();
        let retried = storage
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: p2.id.as_uuid(),
                expected_revision: p2.revision,
                confirm: true,
            })
            .await
            .unwrap();
        assert_eq!(retried.id, p2.id);

        // Case 3: Read-only file inside profile directory is deleted cleanly on Windows/POSIX
        let p3 = storage
            .profiles()
            .create(fabric_input("Readonly File"))
            .await
            .unwrap();
        let p3_dirs = paths.verify_profile_dir(p3.id).unwrap();
        let ro_file = p3_dirs.game.join("config/locked.toml");
        std::fs::write(&ro_file, b"readonly").unwrap();
        let mut perms = std::fs::metadata(&ro_file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_file, perms).unwrap();
        storage
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: p3.id.as_uuid(),
                expected_revision: p3.revision,
                confirm: true,
            })
            .await
            .unwrap();
        assert!(!p3_dirs.root.exists());

        // Case 4: Junction on AppPaths::root itself is rejected with PATH_INVALID
        let link_holder = tempfile::tempdir().unwrap();
        let root_link = link_holder.path().join("redirected_root");
        create_junction(&root_link, outside.path());
        let bad_paths = AppPaths::from_root(&root_link).unwrap();
        assert_eq!(
            error_code(&bad_paths.prepare_database().unwrap_err()),
            "PATH_INVALID"
        );
        std::fs::remove_dir(&root_link).unwrap();

        storage.close().await;
    });
}

#[test]
fn restore_rejects_installing_profile_and_json_null_clears_nullable_fields() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let created = storage
            .profiles()
            .create(fabric_input("Patchable"))
            .await
            .unwrap();
        assert_eq!(created.icon.as_deref(), Some("grass"));
        assert_eq!(created.jvm_memory_mb, Some(4096));

        // JSON patch with explicit null clears icon & resolution while preserving omitted jvm_memory_mb
        let patch: UpdateProfileInput = serde_json::from_value(serde_json::json!({
            "id": created.id.as_uuid(),
            "expected_revision": created.revision,
            "icon": null,
            "resolution": null
        }))
        .unwrap();
        let patched = storage.profiles().update(patch).await.unwrap();
        assert_eq!(patched.icon, None);
        assert_eq!(patched.resolution, None);
        assert_eq!(patched.jvm_memory_mb, Some(4096));
        assert_eq!(patched.account_ref.as_deref(), Some("acct-1"));

        // Installing profile MUST reject restore_profile with PROFILE_LOCKED
        let installing = storage
            .profiles()
            .transition_state(
                patched.id.as_uuid(),
                patched.revision,
                ProfileState::Installing,
                "start_install",
            )
            .await
            .unwrap();
        let err = storage
            .profiles()
            .restore(installing.id.as_uuid(), installing.revision)
            .await
            .unwrap_err();
        assert_eq!(error_code(&err), "PROFILE_LOCKED");
        let still_installing = storage
            .profiles()
            .get(installing.id.as_uuid())
            .await
            .unwrap();
        assert_eq!(still_installing.state, ProfileState::Installing);

        storage.close().await;
    });
}
