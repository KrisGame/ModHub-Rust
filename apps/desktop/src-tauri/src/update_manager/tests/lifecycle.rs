use super::*;
use crate::install_engine::{ActivityRequest, SetActivityRequest};
use modhub::{
    drafts::DraftLoadOutcome,
    profiles::{CloneProfileInput, DeleteProfileInput},
};
use serde_json::json;

#[test]
fn profile_lifecycle_from_search_to_migration_and_clone_disposal() {
    block_on(async {
        let h = TestHarness::new().await;
        let pid = h.create_profile("1.21.1", ProfileLoader::Fabric).await;
        let profiles = h.storage.profiles();
        let dirs = h
            .storage
            .paths()
            .verify_profile_dir(ProfileId::from_uuid(pid).unwrap())
            .unwrap();
        let routes: BTreeMap<_, _> = (1..=3)
            .map(|i| {
                (
                    format!("/aurora{i}.jar"),
                    make_jar_bytes(&format!("aurora{i}")),
                )
            })
            .collect();
        let server = LocalHttpServer::start(routes.clone());
        let provider = MockProvider::new(Source::Modrinth);
        let project = mr_project("aurora");
        for i in 1..=3 {
            let game = if i == 3 { "1.21.2" } else { "1.21.1" };
            let id = format!("version{i}");
            let path = format!("/aurora{i}.jar");
            provider.add_version(
                project.clone(),
                make_version(
                    project.clone(),
                    mr_version(&id),
                    Some(&format!("{i}.0.0")),
                    &[game],
                    &[Loader::Fabric],
                    ReleaseChannel::Release,
                    Some(i),
                ),
                vec![make_direct_file(
                    mr_file_id(&id, &id),
                    &path[1..],
                    &routes[&path],
                    server.url(&path),
                )],
                vec![],
            );
        }
        let query = serde_json::from_value(
            json!({"query":"aurora","sort":"relevance","page":{"kind":"unpaged"}}),
        )
        .unwrap();
        let found = provider
            .search(query, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(found.items.len(), 1);
        let selected = &found.items[0].id;
        assert_eq!(selected, &project);
        let draft = serde_json::from_value(json!({
            "profile_id":pid,"draft_revision":Uuid::new_v4(),"game_version":"1.21.1","loader":"fabric",
            "selections": [{
                "project": selected, "version": mr_version("version1"),
                "file": mr_file_id("version1","version1"), "kind": "mod"
            }]
        })).unwrap();
        h.storage.drafts().save(draft).await.unwrap();
        let DraftLoadOutcome::Loaded(saved) = h.storage.drafts().get(Some(pid)).await.unwrap()
        else {
            panic!("missing draft")
        };
        assert_eq!(fs::read_dir(dirs.game.join("mods")).unwrap().count(), 0);
        let providers: Vec<Arc<dyn ContentProvider>> = vec![provider];
        // Exercise the domain plan and transactional engine on fixture data.
        // Admission of a live plan by PreviewService is a separate IPC check.
        let roots = saved
            .draft
            .selections
            .into_iter()
            .map(|s| PreviewSelectionInput {
                project: s.project,
                version: s.version,
                file: s.file,
                kind: s.kind,
            })
            .collect();
        h.install_initial(
            pid,
            &saved.draft.game_version,
            saved.draft.loader,
            roots,
            &providers,
        )
        .await;
        let jar = dirs.game.join("mods/aurora1.jar");
        let disabled = jar.with_extension("jar.disabled");
        for enabled in [false, true] {
            let scan = h
                .storage
                .profile_snapshots()
                .scan_profile(pid, CancellationToken::new())
                .await
                .unwrap();
            let entry = &scan.snapshot.entries[0];
            assert_eq!(entry.enabled, !enabled);
            let activity = || ActivityRequest {
                profile_id: pid,
                entry_key: entry.key.clone(),
                enabled,
            };
            let preview = h
                .engine
                .preview_content_activity(activity(), &providers, &[])
                .await
                .unwrap();
            assert_eq!(preview.blocked_reason, None);
            let tx = h
                .engine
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
            assert_eq!(tx.state, InstallTransactionState::Completed);
            assert_eq!(jar.exists(), enabled);
            assert_eq!(disabled.exists(), !enabled);
            assert_eq!(
                fs::read(if enabled { &jar } else { &disabled }).unwrap(),
                routes["/aurora1.jar"]
            );
        }

        let check = h
            .updates
            .check_profile_updates(
                serde_json::from_value(json!({"profile_id":pid})).unwrap(),
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert_eq!(check.entries[0].status, UpdateItemStatus::UpdateAvailable);
        let mut update: PlanUpdatesRequest = serde_json::from_value(
            json!({"profile_id":pid,"revision":Uuid::new_v4(),"scope":{"kind":"all_eligible"}}),
        )
        .unwrap();
        let mut plan = h
            .updates
            .plan_profile_updates(
                update.clone(),
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        if !plan.can_apply {
            update.confirmations = plan
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            plan = h
                .updates
                .plan_profile_updates(update, providers.clone(), vec![], &h.storage, &h.jobs)
                .await
                .unwrap();
        }
        assert!(plan.can_apply, "{:?}", plan.blocked_reasons);
        h.updates
            .apply_profile_updates(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: plan.plan.revision,
                    expected_freshness: plan.plan.freshness,
                },
                &h.engine,
            )
            .await
            .unwrap();
        assert!(!jar.exists());
        assert_eq!(
            fs::read(dirs.game.join("mods/aurora2.jar")).unwrap(),
            routes["/aurora2.jar"]
        );

        let world = "saves/Survival/level.dat";
        let config = "config/aurora.toml";
        fs::create_dir(dirs.game.join("saves/Survival")).unwrap();
        fs::write(dirs.game.join(world), b"world").unwrap();
        fs::write(dirs.game.join(config), b"custom").unwrap();
        let manual_bytes = make_jar_bytes("manual");
        fs::write(dirs.game.join("mods/manual.jar"), &manual_bytes).unwrap();
        let mut migration: ProfileMigrationRequest = serde_json::from_value(json!({
            "profile_id": pid, "revision": Uuid::new_v4(),
            "target_game_version": "1.21.2", "target_loader": "fabric"
        }))
        .unwrap();
        let mut target = h
            .updates
            .preview_profile_migration(
                migration.clone(),
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        assert!(!target.can_apply);
        let manual = target
            .items
            .iter()
            .find(|i| i.filename == "manual.jar")
            .unwrap();
        assert_eq!(manual.status, MigrationItemStatus::ManualResolution);
        assert_eq!(
            fs::read(dirs.game.join("mods/manual.jar")).unwrap(),
            manual_bytes
        );
        // A user sets the untracked file aside. No automatic decision or
        // removal is allowed when provenance and dependencies are unknown.
        let reserved = dirs.game.join("manual.jar");
        fs::rename(dirs.game.join("mods/manual.jar"), &reserved).unwrap();
        migration.revision = Uuid::new_v4();
        target = h
            .updates
            .preview_profile_migration(
                migration.clone(),
                providers.clone(),
                vec![],
                &h.storage,
                &h.jobs,
            )
            .await
            .unwrap();
        if !target.can_apply {
            migration.confirmations = target
                .plan
                .actions
                .iter()
                .filter_map(|a| a.confirmation.as_ref().map(|c| c.token.clone()))
                .collect();
            target = h
                .updates
                .preview_profile_migration(migration, providers, vec![], &h.storage, &h.jobs)
                .await
                .unwrap();
        }
        assert!(target.can_apply, "{:?}", target.blocked_reasons);
        let tx = h
            .updates
            .apply_profile_migration(
                ApplyPlannedActionRequest {
                    profile_id: pid,
                    plan_revision: target.plan.revision,
                    expected_freshness: target.plan.freshness,
                },
                &h.engine,
            )
            .await
            .unwrap();
        let source = profiles.get(pid).await.unwrap();
        assert_eq!(source.revision, tx.target_revision);
        assert_eq!(source.game_version, "1.21.2");
        assert_eq!(
            fs::read(dirs.game.join("mods/aurora3.jar")).unwrap(),
            routes["/aurora3.jar"]
        );
        let backups = h
            .updates
            .list_profile_backups(pid, &h.storage)
            .await
            .unwrap();
        assert_eq!(backups.len(), 1);
        let backup = dirs
            .meta
            .join("backups")
            .join(backups[0].backup_id.to_string())
            .join("files/game");

        let copy = profiles
            .clone_profile(CloneProfileInput {
                source_id: pid,
                expected_revision: source.revision,
                name: "Copy".into(),
                copy_worlds: true,
                copy_config: true,
                copy_screenshots: false,
            })
            .await
            .unwrap();
        let copied = h.storage.paths().verify_profile_dir(copy.id).unwrap();
        assert!(!copied.game.join("manual.jar").exists());
        assert!(!copied.game.join("mods/aurora3.jar").exists());
        for path in [world, config] {
            assert_eq!(
                fs::read(copied.game.join(path)).unwrap(),
                fs::read(backup.join(path)).unwrap()
            );
        }
        let id = copy.id.as_uuid();
        let archived = profiles
            .transition_state(id, copy.revision, ProfileState::Archived, "archive_profile")
            .await
            .unwrap();
        let restored = profiles.restore(id, archived.revision).await.unwrap();
        assert_eq!(restored.state, ProfileState::Draft);
        profiles
            .delete_profile(DeleteProfileInput {
                id,
                expected_revision: restored.revision,
                confirm: true,
            })
            .await
            .unwrap();
        assert!(!copied.root.exists());
        assert_eq!(profiles.list(true).await.unwrap().len(), 1);
        for root in [&dirs.game, &backup] {
            assert_eq!(fs::read(root.join(world)).unwrap(), b"world");
            assert_eq!(fs::read(root.join(config)).unwrap(), b"custom");
        }
        assert_eq!(fs::read(reserved).unwrap(), manual_bytes);
        h.engine.shutdown().await;
        h._downloads.begin_shutdown();
        h.jobs.shutdown().await;
        h.storage.close().await;
    });
}
