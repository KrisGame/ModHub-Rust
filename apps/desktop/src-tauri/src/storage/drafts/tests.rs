use modhub::{
    dependencies::resolver::preview::{ChannelPolicy, PinMode},
    drafts::{
        DRAFT_SCHEMA_VERSION, DraftCorruptionReason, DraftLoadOutcome, DraftPinDecision,
        DraftPolicy, DraftRelationContext, DraftRelationKind, DraftRelationOrigin,
        DraftRelationTarget, DraftRelationshipChoice, DraftRemovalDecision, DraftSelectionRecord,
        DraftSide, SaveDraftInput,
    },
    profiles::{CreateProfileInput, DeleteProfileInput, ProfileLoader, UpdateProfileInput},
    providers::{ContentKind, ExternalKey, FileId, Loader, ProjectId, Source, SourceId, VersionId},
};
use tauri::async_runtime::block_on;
use uuid::Uuid;

use crate::{app_paths::AppPaths, storage::Storage};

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

fn mr_file(version: &str, name: &str) -> FileId {
    FileId {
        version: mr_version(version),
        external_file: ExternalKey::try_from(name.to_owned()).unwrap(),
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
        jvm_memory_mb: Some(4096),
        jvm_args: vec![],
        resolution: None,
        account_ref: None,
    }
}

#[test]
fn draft_persists_across_restart_and_isolates_profiles_and_standalone() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile_a = storage
            .profiles()
            .create(create_fabric_profile("Profile A"))
            .await
            .unwrap();
        let profile_b = storage
            .profiles()
            .create(create_fabric_profile("Profile B"))
            .await
            .unwrap();

        // Save rich draft for profile A: selections, files, policies, optional + inferred choices, pins, removals
        let draft_rev_a = Uuid::new_v4();
        let saved_a = storage
            .drafts()
            .save(SaveDraftInput {
                profile_id: Some(profile_a.id.as_uuid()),
                draft_revision: draft_rev_a,
                game_version: "1.21.1".into(),
                loader: Loader::Fabric,
                loader_version: Some("0.16.4".into()),
                java_version: Some("21".into()),
                side: Some(DraftSide::Client),
                datapack_world: Some("SurvivalWorld".into()),
                selections: vec![DraftSelectionRecord {
                    project: mr_project("sodium"),
                    version: mr_version("sod-060"),
                    file: Some(mr_file("sod-060", "sodium-0.6.0.jar")),
                    kind: Some(ContentKind::Mod),
                    pin: PinMode::Version,
                }],
                policy: DraftPolicy {
                    channels: ChannelPolicy::IncludeBeta,
                    allowed_sources: Some(vec![Source::Modrinth]),
                    preferred_source: Some(Source::Modrinth),
                    allow_source_alternatives: false,
                    replace_compatible_installed: true,
                },
                relationship_choices: vec![
                    DraftRelationshipChoice {
                        origin: DraftRelationOrigin {
                            project: mr_project("sodium"),
                            artifact: None,
                        },
                        target: DraftRelationTarget {
                            project: Some(mr_project("iris")),
                            artifact: None,
                            filename: None,
                            declared_mod_id: None,
                        },
                        kind: DraftRelationKind::Optional,
                        context: DraftRelationContext {
                            game_versions: Some(vec!["1.21.1".into()]),
                            loaders: Some(vec![Loader::Fabric]),
                            version_constraint: Some(">=1.7.0".into()),
                        },
                        inferred: false,
                    },
                    DraftRelationshipChoice {
                        origin: DraftRelationOrigin {
                            project: mr_project("cataclysmic"),
                            artifact: None,
                        },
                        target: DraftRelationTarget {
                            project: Some(mr_project("better-combat")),
                            artifact: None,
                            filename: None,
                            declared_mod_id: Some("bettercombat".into()),
                        },
                        kind: DraftRelationKind::Required,
                        context: DraftRelationContext::default(),
                        inferred: true,
                    },
                ],
                pins: vec![DraftPinDecision {
                    target_key: "entry-sodium".into(),
                    mode: PinMode::File,
                }],
                removals: vec![DraftRemovalDecision::ByKey {
                    key: "old-mod".into(),
                }],
            })
            .await
            .unwrap();
        assert_eq!(saved_a.schema_version, DRAFT_SCHEMA_VERSION);
        assert_eq!(saved_a.profile_revision, Some(profile_a.revision));

        // Save separate empty draft for profile B
        let draft_rev_b = Uuid::new_v4();
        storage
            .drafts()
            .save(SaveDraftInput {
                profile_id: Some(profile_b.id.as_uuid()),
                draft_revision: draft_rev_b,
                game_version: "1.21.1".into(),
                loader: Loader::Fabric,
                loader_version: None,
                java_version: None,
                side: None,
                datapack_world: None,
                selections: vec![],
                policy: DraftPolicy::default(),
                relationship_choices: vec![],
                pins: vec![],
                removals: vec![],
            })
            .await
            .unwrap();

        // Save standalone draft (no profile yet)
        let standalone_rev = Uuid::new_v4();
        storage
            .drafts()
            .save(SaveDraftInput {
                profile_id: None,
                draft_revision: standalone_rev,
                game_version: "1.20.1".into(),
                loader: Loader::Forge,
                loader_version: None,
                java_version: None,
                side: Some(DraftSide::Client),
                datapack_world: None,
                selections: vec![DraftSelectionRecord {
                    project: mr_project("jei"),
                    version: mr_version("jei-15"),
                    file: None,
                    kind: Some(ContentKind::Mod),
                    pin: PinMode::None,
                }],
                policy: DraftPolicy::default(),
                relationship_choices: vec![],
                pins: vec![],
                removals: vec![],
            })
            .await
            .unwrap();

        // Close and reopen SQLite (simulated app restart)
        storage.close().await;
        let reopened = Storage::open(&paths).await.unwrap();

        // Verify profile A draft restored cleanly and requires recalculation
        let loaded_a = reopened
            .drafts()
            .get(Some(profile_a.id.as_uuid()))
            .await
            .unwrap();
        match loaded_a {
            DraftLoadOutcome::Loaded(item) => {
                assert_eq!(item.draft.draft_revision, draft_rev_a);
                assert_eq!(item.draft.profile_revision, Some(profile_a.revision));
                assert!(!item.profile_revision_changed);
                assert!(item.recalculation_required);
                assert_eq!(item.draft.selections.len(), 1);
                assert_eq!(item.draft.selections[0].pin, PinMode::Version);
                assert_eq!(item.draft.policy.channels, ChannelPolicy::IncludeBeta);
                assert_eq!(item.draft.relationship_choices.len(), 2);
                assert!(item.draft.relationship_choices[1].inferred);
                assert_eq!(item.draft.pins.len(), 1);
                assert_eq!(item.draft.removals.len(), 1);
                assert_eq!(item.draft.datapack_world.as_deref(), Some("SurvivalWorld"));
            }
            other => panic!("expected Loaded draft A, got {other:?}"),
        }

        // Verify profile B draft is separate & empty
        let loaded_b = reopened
            .drafts()
            .get(Some(profile_b.id.as_uuid()))
            .await
            .unwrap();
        match loaded_b {
            DraftLoadOutcome::Loaded(item) => {
                assert_eq!(item.draft.draft_revision, draft_rev_b);
                assert!(item.draft.selections.is_empty());
            }
            other => panic!("expected Loaded draft B, got {other:?}"),
        }

        // Verify standalone draft is independent
        let loaded_standalone = reopened.drafts().get(None).await.unwrap();
        match loaded_standalone {
            DraftLoadOutcome::Loaded(item) => {
                assert_eq!(item.draft.draft_revision, standalone_rev);
                assert_eq!(item.draft.profile_id, None);
                assert_eq!(item.draft.selections.len(), 1);
            }
            other => panic!("expected Loaded standalone draft, got {other:?}"),
        }

        // Verify BUILD-03: saving drafts NEVER installed any files into profile A's game directory
        let snap_a = reopened
            .profile_snapshots()
            .scan_profile(
                profile_a.id.as_uuid(),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(snap_a.snapshot.entries.is_empty());

        // Rotate profile A revision -> draft load flags profile_revision_changed
        let updated_a = reopened
            .profiles()
            .update(UpdateProfileInput {
                id: profile_a.id.as_uuid(),
                expected_revision: profile_a.revision,
                name: Some("Profile A Renamed".into()),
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
        assert_ne!(updated_a.revision, profile_a.revision);

        let after_rev_change = reopened
            .drafts()
            .get(Some(profile_a.id.as_uuid()))
            .await
            .unwrap();
        match after_rev_change {
            DraftLoadOutcome::Loaded(item) => {
                assert!(item.profile_revision_changed);
                assert_eq!(item.draft.profile_revision, Some(profile_a.revision));
                assert_eq!(item.current_profile_revision, Some(updated_a.revision));
                assert!(item.recalculation_required);
            }
            other => panic!("expected Loaded draft with revision mismatch, got {other:?}"),
        }

        // Deleting profile B cascades deletion of profile B's draft while keeping A and standalone
        reopened
            .profiles()
            .delete_profile(DeleteProfileInput {
                id: profile_b.id.as_uuid(),
                expected_revision: profile_b.revision,
                confirm: true,
            })
            .await
            .unwrap();
        let remaining_draft_count: i64 = sqlx::query_scalar("SELECT count(*) FROM build_drafts")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(remaining_draft_count, 2);

        reopened.close().await;
    });
}

#[test]
fn corrupted_and_unsupported_draft_records_are_reported_without_data_loss() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(temp.path()).unwrap();

    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let profile = storage
            .profiles()
            .create(create_fabric_profile("Corrupt Draft Test"))
            .await
            .unwrap();

        // Inject unsupported future schema_version = 42
        let scope_key = format!("profile:{}", profile.id.as_hyphenated());
        sqlx::query(
            "INSERT INTO build_drafts (scope_key, profile_id, profile_revision, schema_version, draft_revision, payload_json) \
             VALUES (?, ?, ?, 42, ?, ?)",
        )
        .bind(&scope_key)
        .bind(profile.id.as_hyphenated())
        .bind(profile.revision.hyphenated().to_string())
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(r#"{"schema_version":42,"future_field":"preserve_me"}"#)
        .execute(&storage.pool)
        .await
        .unwrap();

        let unsupported = storage
            .drafts()
            .get(Some(profile.id.as_uuid()))
            .await
            .unwrap();
        assert_eq!(
            unsupported,
            DraftLoadOutcome::UnsupportedVersion { schema_version: 42 }
        );
        // Row was NOT deleted silently
        let still_present: i64 =
            sqlx::query_scalar("SELECT count(*) FROM build_drafts WHERE scope_key = ?")
                .bind(&scope_key)
                .fetch_one(&storage.pool)
                .await
                .unwrap();
        assert_eq!(still_present, 1);

        // Inject corrupted schema_version = 1 with forbidden field
        sqlx::query(
            "UPDATE build_drafts SET schema_version = 1, payload_json = ? WHERE scope_key = ?",
        )
        .bind(
            r#"{"schema_version":1,"game_version":"1.21.1","loader":"fabric","confirmations":[]}"#,
        )
        .bind(&scope_key)
        .execute(&storage.pool)
        .await
        .unwrap();

        let corrupted = storage
            .drafts()
            .get(Some(profile.id.as_uuid()))
            .await
            .unwrap();
        assert_eq!(
            corrupted,
            DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::SchemaMismatch
            }
        );

        storage.close().await;
    });
}
