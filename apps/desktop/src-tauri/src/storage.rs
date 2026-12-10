use std::time::Duration;

use sqlx::ConnectOptions;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

use crate::app_paths::AppPaths;
use crate::error::{AppError, ErrorCode};
use crate::profile_watcher::ProfileWatcher;
use modhub::profiles::ProfileLockRegistry;

pub(crate) mod downloads;
pub(crate) mod drafts;
pub(crate) mod install;
pub(crate) mod profile_snapshot;
pub(crate) mod profiles;
pub(crate) mod settings;

static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
pub(crate) struct Storage {
    pool: SqlitePool,
    paths: AppPaths,
    profile_locks: ProfileLockRegistry,
    profile_watcher: ProfileWatcher,
}

impl Storage {
    pub(crate) async fn open(paths: &AppPaths) -> Result<Self, AppError> {
        Self::open_with_migrations(paths, &MIGRATIONS).await
    }

    async fn open_with_migrations(
        paths: &AppPaths,
        migrations: &Migrator,
    ) -> Result<Self, AppError> {
        let prepare_paths = paths.clone();
        let database =
            tauri::async_runtime::spawn_blocking(move || prepare_paths.prepare_database())
                .await
                .map_err(|_| AppError::storage(ErrorCode::StorageUnavailable))??;

        let options = SqliteConnectOptions::new()
            .filename(database)
            .create_if_missing(true)
            .foreign_keys(true)
            .pragma("secure_delete", "ON")
            .busy_timeout(Duration::from_secs(5))
            .disable_statement_logging();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .map_err(|_| AppError::storage(ErrorCode::StorageUnavailable))?;

        if let Err(error) = migrate(&pool, migrations).await {
            pool.close().await;
            return Err(error);
        }

        if modhub::matching::storage::DecisionStorage::new(&pool)
            .cleanup(&tokio_util::sync::CancellationToken::new())
            .await
            .is_err()
        {
            tracing::warn!("Matching cache cleanup could not be completed");
        }

        Ok(Self {
            pool,
            paths: paths.clone(),
            profile_locks: ProfileLockRegistry::new(),
            profile_watcher: ProfileWatcher::default(),
        })
    }

    pub(crate) async fn close(&self) {
        self.pool.close().await;
    }

    pub(crate) fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub(crate) fn profile_locks(&self) -> &ProfileLockRegistry {
        &self.profile_locks
    }

    #[cfg(test)]
    pub(crate) fn pool_for_test(&self) -> &SqlitePool {
        &self.pool
    }

    pub(crate) fn downloads(&self) -> downloads::DownloadStore {
        downloads::DownloadStore::new(self.pool.clone())
    }

    pub(crate) fn settings(&self) -> settings::SettingsService<'_> {
        settings::SettingsService::new(&self.pool)
    }

    pub(crate) fn profiles(&self) -> profiles::ProfileService<'_> {
        profiles::ProfileService::new(&self.pool, &self.paths, &self.profile_locks)
    }

    pub(crate) fn drafts(&self) -> drafts::DraftService<'_> {
        drafts::DraftService::new(&self.pool, &self.paths, &self.profile_locks)
    }

    pub(crate) fn install(&self) -> install::InstallJournalStore {
        install::InstallJournalStore::new(self.pool.clone())
    }

    pub(crate) fn profile_snapshots(&self) -> profile_snapshot::ProfileSnapshotService<'_> {
        profile_snapshot::ProfileSnapshotService::new(
            &self.pool,
            &self.paths,
            &self.profile_locks,
            &self.profile_watcher,
        )
    }

    pub(crate) fn profile_watcher(&self) -> &ProfileWatcher {
        &self.profile_watcher
    }
}

async fn migrate(pool: &SqlitePool, migrations: &Migrator) -> Result<(), AppError> {
    sqlx::query_scalar::<_, i64>("PRAGMA schema_version")
        .fetch_one(pool)
        .await
        .map_err(|_| AppError::storage(ErrorCode::StorageUnavailable))?;

    // SQLx's SQLite migrator does not take a lock across the migration history check.
    let mut transaction = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| AppError::storage(ErrorCode::StorageUnavailable))?;
    if migrations.run(&mut *transaction).await.is_err() {
        if transaction.rollback().await.is_err() {
            tracing::warn!("SQLite migration rollback failed; closing the pool");
        }
        return Err(AppError::storage(ErrorCode::StorageMigrationFailed));
    }
    transaction
        .commit()
        .await
        .map_err(|_| AppError::storage(ErrorCode::StorageMigrationFailed))
}

#[cfg(test)]
mod tests;
