use std::path::Path;

use sqlx::Connection;
use sqlx::sqlite::SqliteConnection;
use tauri::async_runtime::block_on;

use super::*;

fn fixture() -> (tempfile::TempDir, AppPaths) {
    let dir = tempfile::Builder::new()
        .prefix("настройки приложения ")
        .tempdir()
        .unwrap();
    let paths = AppPaths::from_root(dir.path()).unwrap();
    (dir, paths)
}

async fn put_setting(pool: &SqlitePool) {
    sqlx::query("INSERT INTO settings (key, value_json) VALUES (?, ?)")
        .bind("fixture")
        .bind(r#""retained""#)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_setting(connection: &mut SqliteConnection) {
    let value: String = sqlx::query_scalar("SELECT value_json FROM settings WHERE key = 'fixture'")
        .fetch_one(connection)
        .await
        .unwrap();
    assert_eq!(value, r#""retained""#);
}

fn assert_error(result: Result<Storage, AppError>, code: &str, key: &str) {
    let error = serde_json::to_value(result.err().expect("storage should fail")).unwrap();
    let id = error["correlation_id"].as_str().unwrap();
    assert!(id.starts_with("ipc-"));
    assert_eq!(
        error,
        serde_json::json!({
            "code": code, "message_key": key, "params": {}, "retryable": false, "correlation_id": id,
        })
    );
}

#[test]
fn fresh_migration_constraints_and_reopen() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let mut first = storage.pool.acquire().await.unwrap();
        let mut second = storage.pool.acquire().await.unwrap();
        for connection in [&mut first, &mut second] {
            let foreign_keys: i32 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(foreign_keys, 1);
        }
        drop((first, second));
        put_setting(&storage.pool).await;
        for (key, value) in [("fixture", "null"), (" ", "null"), ("invalid", "not json")] {
            assert!(
                sqlx::query("INSERT INTO settings (key, value_json) VALUES (?, ?)")
                    .bind(key)
                    .bind(value)
                    .execute(&storage.pool)
                    .await
                    .is_err()
            );
        }
        storage.close().await;
        assert!(storage.pool.is_closed());

        let reopened = Storage::open(&paths).await.unwrap();
        let migrations: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&reopened.pool)
                .await
                .unwrap();
        assert_eq!(migrations, [1, 2, 3, 4, 5, 6, 7]);
        let mut connection = reopened.pool.acquire().await.unwrap();
        assert_setting(&mut connection).await;
        drop(connection);
        reopened.close().await;
    });
}

#[test]
fn upgrade_from_previous_schema_preserves_settings_and_profiles_and_adds_drafts() {
    let (_root, paths) = fixture();
    let legacy_dir = tempfile::tempdir().unwrap();
    for file in [
        "0001_settings.sql",
        "0002_matching_decisions.sql",
        "0003_profiles.sql",
        "0004_drafts.sql",
        "0005_downloads.sql",
    ] {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("migrations")
                .join(file),
            legacy_dir.path().join(file),
        )
        .unwrap();
    }

    block_on(async {
        let legacy = Migrator::new(legacy_dir.path()).await.unwrap();
        let old_storage = Storage::open_with_migrations(&paths, &legacy)
            .await
            .unwrap();
        put_setting(&old_storage.pool).await;
        let created_profile = old_storage
            .profiles()
            .create(modhub::profiles::CreateProfileInput {
                name: "Pre-migration Fabric".into(),
                description: "retained across migration".into(),
                icon: None,
                game_version: "1.21.1".into(),
                loader: modhub::profiles::ProfileLoader::Fabric,
                loader_version: Some("0.16.4".into()),
                java_selection: None,
                jvm_memory_mb: Some(4096),
                jvm_args: vec!["-XX:+UseG1GC".into()],
                resolution: None,
                account_ref: None,
            })
            .await
            .unwrap();
        let old_versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&old_storage.pool)
                .await
                .unwrap();
        assert_eq!(old_versions, [1, 2, 3, 4, 5]);
        old_storage.close().await;

        let upgraded = Storage::open(&paths).await.unwrap();
        let new_versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&upgraded.pool)
                .await
                .unwrap();
        assert_eq!(new_versions, [1, 2, 3, 4, 5, 6, 7]);
        let mut conn = upgraded.pool.acquire().await.unwrap();
        assert_setting(&mut conn).await;
        drop(conn);

        let retained = upgraded
            .profiles()
            .get(created_profile.id.as_uuid())
            .await
            .unwrap();
        assert_eq!(retained.name, "Pre-migration Fabric");
        assert_eq!(retained.revision, created_profile.revision);
        assert_eq!(
            upgraded
                .drafts()
                .get(Some(created_profile.id.as_uuid()))
                .await
                .unwrap(),
            modhub::drafts::DraftLoadOutcome::NotFound
        );
        // Verify 0005_downloads CHECK constraints: query string in target_url rejected.
        assert!(
            sqlx::query(
                "INSERT INTO downloads (id, kind, source, dedup_key, target_url, filename, state) \
                 VALUES (?, 'mod', 'modrinth', 'k', 'https://cdn.modrinth.com/a.jar?token=secret', 'a.jar', 'queued')"
            )
            .bind(uuid::Uuid::new_v4().hyphenated().to_string())
            .execute(&upgraded.pool)
            .await
            .is_err()
        );
        assert!(upgraded.downloads().list_all().await.unwrap().is_empty());
        upgraded.close().await;
    });
}

#[test]
fn concurrent_initializations_apply_migration_once() {
    let (root, paths) = fixture();
    let other_paths = AppPaths::from_root(root.path()).unwrap();
    let other = std::thread::spawn(move || block_on(Storage::open(&other_paths)));
    let first = block_on(Storage::open(&paths)).unwrap();
    let second = other.join().unwrap().unwrap();
    block_on(async {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(&second.pool)
            .await
            .unwrap();
        assert_eq!(count, 7);
        first.close().await;
        second.close().await;
    });
}

#[test]
fn inaccessible_data_directory_and_invalid_database_are_preserved() {
    let (_root, paths) = fixture();
    block_on(async {
        std::fs::write(paths.data(), b"not a directory").unwrap();
        assert_error(
            Storage::open(&paths).await,
            "PATH_INVALID",
            "error.path_invalid",
        );
        assert_eq!(std::fs::read(paths.data()).unwrap(), b"not a directory");

        std::fs::remove_file(paths.data()).unwrap();
        std::fs::create_dir(paths.data()).unwrap();
        std::fs::write(paths.database(), b"not sqlite").unwrap();
        assert_error(
            Storage::open(&paths).await,
            "STORAGE_UNAVAILABLE",
            "error.storage_unavailable",
        );
        assert_eq!(std::fs::read(paths.database()).unwrap(), b"not sqlite");
    });
}

#[test]
fn failing_upgrade_rolls_back_and_keeps_previous_database() {
    let (_root, paths) = fixture();
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("0001_settings.sql"),
            include_bytes!("../../migrations/0001_settings.sql"),
        )
        .unwrap();
        let previous = Migrator::new(dir.path()).await.unwrap();
        let storage = Storage::open_with_migrations(&paths, &previous)
            .await
            .unwrap();
        put_setting(&storage.pool).await;
        storage.close().await;

        std::fs::write(
            dir.path().join("0002_failure.sql"),
            include_bytes!("../../../../../tests/fixtures/storage/0002_failure.sql"),
        )
        .unwrap();
        let upgrade = Migrator::new(dir.path()).await.unwrap();
        assert_error(
            Storage::open_with_migrations(&paths, &upgrade).await,
            "STORAGE_MIGRATION_FAILED",
            "error.storage_migration_failed",
        );

        let storage = Storage::open(&paths).await.unwrap();
        let versions: Vec<i64> = sqlx::query_scalar("SELECT version FROM _sqlx_migrations")
            .fetch_all(&storage.pool)
            .await
            .unwrap();
        assert_eq!(versions, [1, 2, 3, 4, 5, 6, 7]);
        let mut connection = storage.pool.acquire().await.unwrap();
        assert_setting(&mut connection).await;
        drop(connection);
        storage.close().await;
    });
}

#[test]
fn checksum_mismatch_keeps_settings_and_migration_history() {
    let (_root, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        put_setting(&storage.pool).await;
        sqlx::query("UPDATE _sqlx_migrations SET checksum = X'01' WHERE version = 1")
            .execute(&storage.pool)
            .await
            .unwrap();
        storage.close().await;

        assert_error(
            Storage::open(&paths).await,
            "STORAGE_MIGRATION_FAILED",
            "error.storage_migration_failed",
        );
        let mut connection = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(paths.database())
                .read_only(true),
        )
        .await
        .unwrap();
        assert_setting(&mut connection).await;
        let checksum: Vec<u8> = sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert_eq!(checksum, [1]);
        connection.close().await.unwrap();
    });
}
