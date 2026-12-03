use std::sync::Barrier;

use tauri::async_runtime::block_on;

use super::*;

#[test]
fn language_fallback_atomic_write_and_legacy_theme_update() {
    let (_dir, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let save = |theme, language| SettingsUpdate {
            theme,
            language: LanguageUpdate(language),
        };
        assert_eq!(
            storage.settings().read().await.unwrap().language,
            Language::System
        );
        sqlx::query("INSERT INTO settings (key, value_json) VALUES ('language', 'null')")
            .execute(&storage.pool)
            .await
            .unwrap();
        assert_eq!(
            storage.settings().read().await.unwrap().language,
            Language::System
        );
        storage
            .settings()
            .save(save(Theme::Dark, Some(Language::Ru)))
            .await
            .unwrap();
        storage.close().await;
        let storage = Storage::open(&paths).await.unwrap();
        assert_eq!(
            storage.settings().read().await.unwrap(),
            Settings {
                theme: Theme::Dark,
                language: Language::Ru
            }
        );
        assert_eq!(
            storage
                .settings()
                .save(save(Theme::Light, None))
                .await
                .unwrap()
                .language,
            Language::Ru
        );
        sqlx::query("CREATE TRIGGER reject_language BEFORE UPDATE ON settings WHEN NEW.key = 'language' BEGIN SELECT RAISE(ABORT, 'fixture'); END")
            .execute(&storage.pool).await.unwrap();
        assert!(
            storage
                .settings()
                .save(save(Theme::Dark, Some(Language::En)))
                .await
                .is_err()
        );
        assert_eq!(
            storage.settings().read().await.unwrap(),
            Settings {
                theme: Theme::Light,
                language: Language::Ru
            }
        );
        storage.close().await;
    });
}
use crate::{app_paths::AppPaths, storage::Storage};

fn fixture() -> (tempfile::TempDir, AppPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(dir.path()).unwrap();
    (dir, paths)
}

fn assert_code(error: AppError, code: &str) {
    assert_eq!(serde_json::to_value(error).unwrap()["code"], code);
}

#[test]
fn defaults_are_read_without_writes_and_saved_theme_survives_reopen() {
    let (_dir, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        assert_eq!(
            storage.settings().read().await.unwrap().theme,
            Theme::System
        );
        let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM settings")
            .fetch_one(&storage.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        let saved = storage
            .settings()
            .save(SettingsUpdate {
                theme: Theme::Dark,
                language: LanguageUpdate::default(),
            })
            .await
            .unwrap();
        assert_eq!(saved.theme, Theme::Dark);
        storage.close().await;

        let reopened = Storage::open(&paths).await.unwrap();
        assert_eq!(reopened.settings().read().await.unwrap(), saved);
        reopened.close().await;
    });
}

#[test]
fn invalid_values_are_preserved_until_a_valid_replacement_is_saved() {
    let (_dir, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        let mut connection = storage.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *connection)
            .await
            .unwrap();
        for value in [r#""unrecognised""#, "null", "false", "{"] {
            sqlx::query("INSERT OR REPLACE INTO settings (key, value_json) VALUES ('theme', ?)")
                .bind(value)
                .execute(&mut *connection)
                .await
                .unwrap();
            assert_code(
                storage.settings().read().await.unwrap_err(),
                "SETTINGS_INVALID",
            );
            let unchanged = sqlx::query_scalar::<_, String>("SELECT value_json FROM settings")
                .fetch_one(&mut *connection)
                .await
                .unwrap();
            assert_eq!(unchanged, value);
        }
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        storage
            .settings()
            .save(SettingsUpdate {
                theme: Theme::Light,
                language: LanguageUpdate::default(),
            })
            .await
            .unwrap();
        assert_eq!(storage.settings().read().await.unwrap().theme, Theme::Light);
        storage.close().await;
    });
}

#[test]
fn commit_failure_rolls_back_theme_and_trigger_side_effects() {
    let (_dir, paths) = fixture();
    block_on(async {
        let storage = Storage::open(&paths).await.unwrap();
        storage
            .settings()
            .save(SettingsUpdate {
                theme: Theme::Light,
                language: LanguageUpdate::default(),
            })
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE parents (id INTEGER PRIMARY KEY);
             CREATE TABLE children (
                 parent INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER reject_commit AFTER UPDATE ON settings
             BEGIN INSERT INTO children (parent) VALUES (42); END;",
        )
        .execute(&storage.pool)
        .await
        .unwrap();
        assert_code(
            storage
                .settings()
                .save(SettingsUpdate {
                    theme: Theme::Dark,
                    language: LanguageUpdate::default(),
                })
                .await
                .unwrap_err(),
            "SETTINGS_WRITE_FAILED",
        );
        storage.close().await;
        let reopened = Storage::open(&paths).await.unwrap();
        assert_eq!(
            reopened.settings().read().await.unwrap().theme,
            Theme::Light
        );
        let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM children")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        reopened.close().await;
        assert_code(
            reopened.settings().read().await.unwrap_err(),
            "SETTINGS_READ_FAILED",
        );
    });
}

#[test]
fn concurrent_writers_share_one_atomic_value() {
    let (_dir, paths) = fixture();
    let first = block_on(Storage::open(&paths)).unwrap();
    let second = block_on(Storage::open(&paths)).unwrap();
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            start.wait();
            block_on(second.settings().save(SettingsUpdate {
                theme: Theme::Light,
                language: LanguageUpdate::default(),
            }))
            .unwrap()
        });
        start.wait();
        let saved = block_on(first.settings().save(SettingsUpdate {
            theme: Theme::Dark,
            language: LanguageUpdate::default(),
        }))
        .unwrap();
        assert_eq!(saved.theme, Theme::Dark);
        assert_eq!(worker.join().unwrap().theme, Theme::Light);
    });
    block_on(async {
        let rows = sqlx::query_scalar::<_, String>("SELECT value_json FROM settings")
            .fetch_all(&first.pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let theme = first.settings().read().await.unwrap().theme;
        assert!(matches!(theme, Theme::Light | Theme::Dark));
        assert_eq!(theme, second.settings().read().await.unwrap().theme);
        first.close().await;
        second.close().await;
    });
}
