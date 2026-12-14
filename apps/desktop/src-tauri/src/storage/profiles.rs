//! SQLite-backed ProfileManager with isolated profile directories,
//! optimistic revision concurrency, lifecycle guards, and per-profile locks.

use modhub::error::{AppError, ErrorCode};
use modhub::profiles::{
    CloneProfileInput, CreateProfileInput, DeleteProfileInput, DeleteProfileResult,
    MAX_PROFILE_SHORT_FIELD_LEN, Profile, ProfileId, ProfileLoader, ProfileLockRegistry,
    ProfileState, UpdateProfileInput, WindowResolution, validate_description,
    validate_game_version, validate_jvm_args, validate_jvm_memory, validate_loader_version,
    validate_name, validate_optional_short, validate_v4_uuid,
};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

use crate::app_paths::AppPaths;

#[derive(FromRow)]
struct ProfileRow {
    id: String,
    name: String,
    description: String,
    icon: Option<String>,
    game_version: String,
    loader_family: String,
    loader_version: Option<String>,
    java_selection: Option<String>,
    jvm_memory_mb: Option<i64>,
    jvm_args_json: String,
    resolution_width: Option<i64>,
    resolution_height: Option<i64>,
    account_ref: Option<String>,
    state: String,
    revision: String,
    created_at: String,
    updated_at: String,
    last_played_at: Option<String>,
    playtime_seconds: i64,
}

impl TryFrom<ProfileRow> for Profile {
    type Error = AppError;

    fn try_from(row: ProfileRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::ProfileStorageFailed, "profile_read");
        let id = ProfileId::parse_str(&row.id).map_err(|_| storage_err())?;
        let revision = Uuid::parse_str(&row.revision)
            .ok()
            .filter(|u| u.get_version() == Some(uuid::Version::Random))
            .ok_or_else(storage_err)?;
        let loader = ProfileLoader::parse_db(&row.loader_family)?;
        let state = ProfileState::parse_db(&row.state)?;
        let jvm_args: Vec<String> =
            serde_json::from_str(&row.jvm_args_json).map_err(|_| storage_err())?;
        let jvm_memory_mb = match row.jvm_memory_mb {
            None => None,
            Some(v) => Some(u32::try_from(v).map_err(|_| storage_err())?),
        };
        let resolution = match (row.resolution_width, row.resolution_height) {
            (None, None) => None,
            (Some(w), Some(h)) => Some(WindowResolution {
                width: u32::try_from(w).map_err(|_| storage_err())?,
                height: u32::try_from(h).map_err(|_| storage_err())?,
            }),
            _ => return Err(storage_err()),
        };
        let playtime_seconds = u64::try_from(row.playtime_seconds).map_err(|_| storage_err())?;

        Ok(Profile {
            id,
            name: row.name,
            description: row.description,
            icon: row.icon,
            game_version: row.game_version,
            loader,
            loader_version: row.loader_version,
            java_selection: row.java_selection,
            jvm_memory_mb,
            jvm_args,
            resolution,
            account_ref: row.account_ref,
            state,
            revision,
            directory_name: id.relative_dir_name(),
            created_at: row.created_at,
            updated_at: row.updated_at,
            last_played_at: row.last_played_at,
            playtime_seconds,
        })
    }
}

const SELECT_BY_ID: &str = "\
    SELECT id, name, description, icon, game_version, loader_family, loader_version, \
    java_selection, jvm_memory_mb, jvm_args_json, resolution_width, resolution_height, \
    account_ref, state, revision, created_at, updated_at, last_played_at, playtime_seconds \
    FROM profiles WHERE id = ?";

const SELECT_ACTIVE: &str = "\
    SELECT id, name, description, icon, game_version, loader_family, loader_version, \
    java_selection, jvm_memory_mb, jvm_args_json, resolution_width, resolution_height, \
    account_ref, state, revision, created_at, updated_at, last_played_at, playtime_seconds \
    FROM profiles WHERE state NOT IN ('archived', 'deleting') \
    ORDER BY updated_at DESC, id ASC";

const SELECT_WITH_ARCHIVED: &str = "\
    SELECT id, name, description, icon, game_version, loader_family, loader_version, \
    java_selection, jvm_memory_mb, jvm_args_json, resolution_width, resolution_height, \
    account_ref, state, revision, created_at, updated_at, last_played_at, playtime_seconds \
    FROM profiles WHERE state != 'deleting' \
    ORDER BY updated_at DESC, id ASC";

pub(crate) struct ProfileService<'a> {
    pool: &'a SqlitePool,
    paths: &'a AppPaths,
    locks: &'a ProfileLockRegistry,
}

impl<'a> ProfileService<'a> {
    pub(crate) fn new(
        pool: &'a SqlitePool,
        paths: &'a AppPaths,
        locks: &'a ProfileLockRegistry,
    ) -> Self {
        Self { pool, paths, locks }
    }

    pub(crate) async fn list(&self, include_archived: bool) -> Result<Vec<Profile>, AppError> {
        let query = if include_archived {
            SELECT_WITH_ARCHIVED
        } else {
            SELECT_ACTIVE
        };
        let rows: Vec<ProfileRow> = sqlx::query_as(query)
            .fetch_all(self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, "list_profiles"))?;
        rows.into_iter().map(Profile::try_from).collect()
    }

    pub(crate) async fn get(&self, id: Uuid) -> Result<Profile, AppError> {
        let id = ProfileId::from_uuid(id)?;
        let row: Option<ProfileRow> = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, "get_profile"))?;
        let row = row.ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, "get_profile"))?;
        Profile::try_from(row)
    }

    pub(crate) async fn create(&self, input: CreateProfileInput) -> Result<Profile, AppError> {
        const OP: &str = "create_profile";
        let name = validate_name(&input.name, OP)?;
        let description = validate_description(&input.description, OP)?;
        let icon = validate_optional_short(input.icon, MAX_PROFILE_SHORT_FIELD_LEN, OP)?;
        let game_version = validate_game_version(&input.game_version, OP)?;
        let loader_version = validate_loader_version(input.loader, input.loader_version, OP)?;
        let java_selection =
            validate_optional_short(input.java_selection, MAX_PROFILE_SHORT_FIELD_LEN, OP)?;
        let jvm_memory_mb = validate_jvm_memory(input.jvm_memory_mb, OP)?;
        let jvm_args = validate_jvm_args(input.jvm_args, OP)?;
        let resolution = input.resolution.map(|r| r.validate(OP)).transpose()?;
        let account_ref =
            validate_optional_short(input.account_ref, MAX_PROFILE_SHORT_FIELD_LEN, OP)?;

        let id = ProfileId::generate();
        let revision = Uuid::new_v4();
        let _guard = self.locks.try_acquire(id, OP)?;

        // Prepare isolated directory structure outside any SQLite transaction.
        let paths = self.paths.clone();
        tauri::async_runtime::spawn_blocking(move || paths.prepare_profile_dirs(id))
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))??;

        let jvm_args_json = serde_json::to_string(&jvm_args)
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        let insert_result = self
            .insert_row(
                id,
                &name,
                &description,
                icon.as_deref(),
                &game_version,
                input.loader,
                loader_version.as_deref(),
                java_selection.as_deref(),
                jvm_memory_mb,
                &jvm_args_json,
                resolution,
                account_ref.as_deref(),
                ProfileState::Draft,
                revision,
                OP,
            )
            .await;

        match insert_result {
            Ok(profile) => Ok(profile),
            Err(error) => {
                // Best-effort cleanup of the newly created isolated directory on DB failure.
                let cleanup_paths = self.paths.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    cleanup_paths.remove_profile_dir(id)
                })
                .await;
                Err(error)
            }
        }
    }

    pub(crate) async fn update(&self, input: UpdateProfileInput) -> Result<Profile, AppError> {
        const OP: &str = "update_profile";
        let id = ProfileId::from_uuid(input.id)?;
        let expected_revision = validate_v4_uuid(input.expected_revision, OP)?;

        let next_name = input
            .name
            .as_deref()
            .map(|v| validate_name(v, OP))
            .transpose()?;
        let next_description = input
            .description
            .as_deref()
            .map(|v| validate_description(v, OP))
            .transpose()?;
        let next_icon = input
            .icon
            .map(|opt| validate_optional_short(opt, MAX_PROFILE_SHORT_FIELD_LEN, OP))
            .transpose()?;
        let next_java = input
            .java_selection
            .map(|opt| validate_optional_short(opt, MAX_PROFILE_SHORT_FIELD_LEN, OP))
            .transpose()?;
        let next_memory = input
            .jvm_memory_mb
            .map(|opt| validate_jvm_memory(opt, OP))
            .transpose()?;
        let next_args = input
            .jvm_args
            .map(|args| validate_jvm_args(args, OP))
            .transpose()?;
        let next_resolution = input
            .resolution
            .map(|opt| opt.map(|r| r.validate(OP)).transpose())
            .transpose()?;
        let next_account = input
            .account_ref
            .map(|opt| validate_optional_short(opt, MAX_PROFILE_SHORT_FIELD_LEN, OP))
            .transpose()?;

        let _guard = self.locks.try_acquire(id, OP)?;

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        let current_row: Option<ProfileRow> = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        let current = current_row
            .ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, OP))
            .and_then(Profile::try_from)?;

        if current.state.is_busy() {
            return Err(AppError::new(ErrorCode::ProfileLocked, OP));
        }
        ensure_no_active_install_tx(&mut tx, id, true, OP).await?;
        if !current.state.allows_metadata_update() {
            return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
        }
        if current.revision != expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let name = next_name.unwrap_or(current.name);
        let description = next_description.unwrap_or(current.description);
        let icon = next_icon.unwrap_or(current.icon);
        let java_selection = next_java.unwrap_or(current.java_selection);
        let jvm_memory_mb = next_memory.unwrap_or(current.jvm_memory_mb);
        let jvm_args = next_args.unwrap_or(current.jvm_args);
        let resolution = next_resolution.unwrap_or(current.resolution);
        let account_ref = next_account.unwrap_or(current.account_ref);
        let jvm_args_json = serde_json::to_string(&jvm_args)
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        let new_revision = Uuid::new_v4();

        let res = sqlx::query(
            "UPDATE profiles \
             SET name = ?, description = ?, icon = ?, java_selection = ?, \
                 jvm_memory_mb = ?, jvm_args_json = ?, resolution_width = ?, \
                 resolution_height = ?, account_ref = ?, revision = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND revision = ?",
        )
        .bind(&name)
        .bind(&description)
        .bind(icon.as_deref())
        .bind(java_selection.as_deref())
        .bind(jvm_memory_mb.map(i64::from))
        .bind(&jvm_args_json)
        .bind(resolution.map(|r| i64::from(r.width)))
        .bind(resolution.map(|r| i64::from(r.height)))
        .bind(account_ref.as_deref())
        .bind(new_revision.hyphenated().to_string())
        .bind(id.as_hyphenated())
        .bind(expected_revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        if res.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let updated_row: ProfileRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        Profile::try_from(updated_row)
    }

    pub(crate) async fn transition_state(
        &self,
        id: Uuid,
        expected_revision: Uuid,
        target: ProfileState,
        op: &'static str,
    ) -> Result<Profile, AppError> {
        let id = ProfileId::from_uuid(id)?;
        let expected_revision = validate_v4_uuid(expected_revision, op)?;
        let _guard = self.locks.try_acquire(id, op)?;

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        let current_row: Option<ProfileRow> = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;
        let current = current_row
            .ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, op))
            .and_then(Profile::try_from)?;

        if current.state.is_busy() && !current.state.can_transition_to(target) {
            return Err(AppError::new(ErrorCode::ProfileLocked, op));
        }
        ensure_no_active_install_tx(&mut tx, id, true, op).await?;
        if !current.state.can_transition_to(target) {
            return Err(AppError::new(ErrorCode::ProfileInvalidState, op));
        }
        if current.revision != expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, op));
        }

        let new_revision = Uuid::new_v4();
        let res = sqlx::query(
            "UPDATE profiles \
             SET state = ?, revision = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND revision = ?",
        )
        .bind(target.as_str())
        .bind(new_revision.hyphenated().to_string())
        .bind(id.as_hyphenated())
        .bind(expected_revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        if res.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, op));
        }

        let updated_row: ProfileRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        Profile::try_from(updated_row)
    }

    /// Restores an `Archived` profile back to `Draft` (never `Ready` until files
    /// are re-verified). Rejects busy states (`installing`/`running`/`deleting`)
    /// with `ProfileLocked` and non-archived states with `ProfileInvalidState`.
    pub(crate) async fn restore(
        &self,
        id: Uuid,
        expected_revision: Uuid,
    ) -> Result<Profile, AppError> {
        const OP: &str = "restore_profile";
        let id = ProfileId::from_uuid(id)?;
        let expected_revision = validate_v4_uuid(expected_revision, OP)?;
        let _guard = self.locks.try_acquire(id, OP)?;

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        let current_row: Option<ProfileRow> = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        let current = current_row
            .ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, OP))
            .and_then(Profile::try_from)?;

        if current.state.is_busy() {
            return Err(AppError::new(ErrorCode::ProfileLocked, OP));
        }
        if current.state != ProfileState::Archived {
            return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
        }
        if current.revision != expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let new_revision = Uuid::new_v4();
        let res = sqlx::query(
            "UPDATE profiles \
             SET state = 'draft', revision = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND revision = ? AND state = 'archived'",
        )
        .bind(new_revision.hyphenated().to_string())
        .bind(id.as_hyphenated())
        .bind(expected_revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        if res.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let updated_row: ProfileRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        Profile::try_from(updated_row)
    }

    pub(crate) async fn clone_profile(
        &self,
        input: CloneProfileInput,
    ) -> Result<Profile, AppError> {
        const OP: &str = "clone_profile";
        let source_id = ProfileId::from_uuid(input.source_id)?;
        let name = validate_name(&input.name, OP)?;
        let expected_revision = validate_v4_uuid(input.expected_revision, OP)?;
        // Keep the source locked through copying and publication of the clone.
        let _src_guard = self.locks.try_acquire(source_id, OP)?;

        let source = self.get(source_id.as_uuid()).await?;
        if !source.state.allows_clone() {
            let code = if source.state == ProfileState::NeedsRepair {
                ErrorCode::ProfileNeedsRepair
            } else {
                ErrorCode::ProfileLocked
            };
            return Err(AppError::new(code, OP));
        }
        if source.revision != expected_revision {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }
        {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
            ensure_no_active_install_tx(&mut tx, source_id, true, OP).await?;
            tx.commit()
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        }

        let new_id = ProfileId::generate();
        let new_revision = Uuid::new_v4();
        let _dst_guard = self.locks.try_acquire(new_id, OP)?;

        // Prepare new isolated directory and copy ONLY explicitly selected subdirs
        // under one shared entry/byte budget.
        let mut subdirs: Vec<&'static str> = Vec::with_capacity(3);
        if input.copy_worlds {
            subdirs.push("saves");
        }
        if input.copy_config {
            subdirs.push("config");
        }
        if input.copy_screenshots {
            subdirs.push("screenshots");
        }
        let paths = self.paths.clone();
        let fs_result = tauri::async_runtime::spawn_blocking(move || {
            paths.verify_profile_dir(source_id)?;
            paths.prepare_profile_dirs(new_id)?;
            if !subdirs.is_empty()
                && let Err(error) = paths.copy_profile_subtrees(source_id, new_id, &subdirs)
            {
                let _ = paths.remove_profile_dir(new_id);
                return Err(error);
            }
            Ok(())
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        fs_result?;

        let jvm_args_json = serde_json::to_string(&source.jvm_args)
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        let insert_result = self
            .insert_row(
                new_id,
                &name,
                &source.description,
                source.icon.as_deref(),
                &source.game_version,
                source.loader,
                source.loader_version.as_deref(),
                source.java_selection.as_deref(),
                source.jvm_memory_mb,
                &jvm_args_json,
                source.resolution,
                source.account_ref.as_deref(),
                ProfileState::Draft,
                new_revision,
                OP,
            )
            .await;

        match insert_result {
            Ok(profile) => Ok(profile),
            Err(error) => {
                let cleanup_paths = self.paths.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    cleanup_paths.remove_profile_dir(new_id)
                })
                .await;
                Err(error)
            }
        }
    }

    pub(crate) async fn delete_profile(
        &self,
        input: DeleteProfileInput,
    ) -> Result<DeleteProfileResult, AppError> {
        self.delete_profile_with_recovery_confirmation(input, false)
            .await
    }

    pub(crate) async fn delete_profile_with_recovery_confirmation(
        &self,
        input: DeleteProfileInput,
        confirm_recovery_loss: bool,
    ) -> Result<DeleteProfileResult, AppError> {
        const OP: &str = "delete_profile";
        if !input.confirm {
            return Err(AppError::invalid_request(OP));
        }
        let id = ProfileId::from_uuid(input.id)?;
        let expected_revision = validate_v4_uuid(input.expected_revision, OP)?;
        let _guard = self.locks.try_acquire(id, OP)?;

        // Phase 1: mark profile as `deleting` in a short SQLite transaction while
        // preserving `revision` so a retry after a transient FS error succeeds.
        {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

            let current_row: Option<ProfileRow> = sqlx::query_as(SELECT_BY_ID)
                .bind(id.as_hyphenated())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
            let current = current_row
                .ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, OP))
                .and_then(Profile::try_from)?;

            if !current.state.allows_delete() {
                return Err(AppError::new(ErrorCode::ProfileLocked, OP));
            }
            if current.state == ProfileState::NeedsRepair && !confirm_recovery_loss {
                return Err(AppError::new(ErrorCode::ProfileNeedsRepair, OP));
            }
            ensure_no_active_install_tx(&mut tx, id, !confirm_recovery_loss, OP).await?;
            if current.revision != expected_revision {
                return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
            }

            if current.state != ProfileState::Deleting {
                let res = sqlx::query(
                    "UPDATE profiles \
                     SET state = 'deleting', \
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                     WHERE id = ? AND revision = ?",
                )
                .bind(id.as_hyphenated())
                .bind(expected_revision.hyphenated().to_string())
                .execute(&mut *tx)
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

                if res.rows_affected() != 1 {
                    return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
                }
            }
            tx.commit()
                .await
                .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        }

        // Phase 2: remove ONLY this profile's isolated directory (no symlink/junction traversal).
        let paths = self.paths.clone();
        tauri::async_runtime::spawn_blocking(move || paths.remove_profile_dir(id))
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))??;

        // Phase 3: remove the DB record once directory removal succeeded.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        let deleted = sqlx::query(
            "DELETE FROM profiles WHERE id = ? AND state = 'deleting' AND revision = ?",
        )
        .bind(id.as_hyphenated())
        .bind(expected_revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
        if deleted.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileStorageFailed, OP));
        }
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        Ok(DeleteProfileResult {
            id,
            directory_name: id.relative_dir_name(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_row(
        &self,
        id: ProfileId,
        name: &str,
        description: &str,
        icon: Option<&str>,
        game_version: &str,
        loader: ProfileLoader,
        loader_version: Option<&str>,
        java_selection: Option<&str>,
        jvm_memory_mb: Option<u32>,
        jvm_args_json: &str,
        resolution: Option<WindowResolution>,
        account_ref: Option<&str>,
        state: ProfileState,
        revision: Uuid,
        op: &'static str,
    ) -> Result<Profile, AppError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        sqlx::query(
            "INSERT INTO profiles ( \
                id, name, description, icon, game_version, loader_family, loader_version, \
                java_selection, jvm_memory_mb, jvm_args_json, resolution_width, resolution_height, \
                account_ref, state, revision \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id.as_hyphenated())
        .bind(name)
        .bind(description)
        .bind(icon)
        .bind(game_version)
        .bind(loader.as_str())
        .bind(loader_version)
        .bind(java_selection)
        .bind(jvm_memory_mb.map(i64::from))
        .bind(jvm_args_json)
        .bind(resolution.map(|r| i64::from(r.width)))
        .bind(resolution.map(|r| i64::from(r.height)))
        .bind(account_ref)
        .bind(state.as_str())
        .bind(revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        let row: ProfileRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;

        Profile::try_from(row)
    }
}

async fn ensure_no_active_install_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    profile_id: ProfileId,
    block_needs_repair: bool,
    op: &'static str,
) -> Result<(), AppError> {
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM install_transactions \
         WHERE profile_id = ? \
           AND state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed')",
    )
    .bind(profile_id.as_hyphenated())
    .fetch_all(&mut **tx)
    .await
    .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, op))?;
    for state in states {
        if state == "needs_repair" {
            if block_needs_repair {
                return Err(AppError::new(ErrorCode::ProfileNeedsRepair, op));
            }
        } else {
            return Err(AppError::new(ErrorCode::ProfileLocked, op));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
