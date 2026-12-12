//! SQLite-backed persistent installation draft service (BUILD-03, BUILD-04).

use modhub::{
    drafts::{
        DRAFT_SCHEMA_VERSION, DraftLoadOutcome, DraftScope, MAX_DRAFT_PAYLOAD_BYTES,
        PersistentDraft, SaveDraftInput, parse_stored_draft, validate_save_draft_input,
    },
    error::{AppError, ErrorCode},
    profiles::{ProfileLoader, ProfileLockRegistry, ProfileState},
    providers::Loader,
};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

use crate::{app_paths::AppPaths, storage::profiles::ProfileService};

#[derive(FromRow)]
struct DraftRow {
    profile_id: Option<String>,
    profile_revision: Option<String>,
    schema_version: i64,
    draft_revision: String,
    payload_json: String,
    updated_at: String,
}

const SELECT_DRAFT_BY_SCOPE: &str = "\
    SELECT profile_id, profile_revision, schema_version, draft_revision, payload_json, updated_at \
    FROM build_drafts WHERE scope_key = ?";

pub(crate) struct DraftService<'a> {
    pool: &'a SqlitePool,
    paths: &'a AppPaths,
    locks: &'a ProfileLockRegistry,
}

impl<'a> DraftService<'a> {
    pub(crate) fn new(
        pool: &'a SqlitePool,
        paths: &'a AppPaths,
        locks: &'a ProfileLockRegistry,
    ) -> Self {
        Self { pool, paths, locks }
    }

    pub(crate) async fn get(&self, profile_id: Option<Uuid>) -> Result<DraftLoadOutcome, AppError> {
        let scope = DraftScope::from_optional_uuid(profile_id)?;
        let current_profile_revision = match scope {
            DraftScope::Standalone => None,
            DraftScope::Profile(id) => {
                let profile = ProfileService::new(self.pool, self.paths, self.locks)
                    .get(id.as_uuid())
                    .await?;
                Some(profile.revision)
            }
        };

        let row: Option<DraftRow> = sqlx::query_as(SELECT_DRAFT_BY_SCOPE)
            .bind(scope.scope_key())
            .fetch_optional(self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, "get_build_draft"))?;

        let Some(row) = row else {
            return Ok(DraftLoadOutcome::NotFound);
        };

        Ok(parse_stored_draft(
            row.schema_version,
            row.profile_id.as_deref(),
            row.profile_revision.as_deref(),
            &row.draft_revision,
            &row.payload_json,
            row.updated_at,
            scope,
            current_profile_revision,
        ))
    }

    pub(crate) async fn save(&self, input: SaveDraftInput) -> Result<PersistentDraft, AppError> {
        self.save_checked(input, None).await
    }

    pub(crate) async fn save_checked(
        &self,
        input: SaveDraftInput,
        expected: Option<Option<Uuid>>,
    ) -> Result<PersistentDraft, AppError> {
        const OP: &str = "save_build_draft";
        let (scope, draft_revision, mut payload) = validate_save_draft_input(input, OP)?;

        let _profile_guard = match scope {
            DraftScope::Standalone => None,
            DraftScope::Profile(id) => Some(self.locks.try_acquire(id, OP)?),
        };

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;

        let profile_revision = match scope {
            DraftScope::Standalone => None,
            DraftScope::Profile(id) => {
                let row: Option<(String, String, String, String, Option<String>)> = sqlx::query_as(
                    "SELECT state, revision, game_version, loader_family, loader_version \
                         FROM profiles WHERE id = ?",
                )
                .bind(id.as_hyphenated())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;
                let (state_str, rev_str, game_version, loader_family, loader_version) =
                    row.ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, OP))?;
                let state = ProfileState::parse_db(&state_str)?;
                if state.is_busy() {
                    return Err(AppError::new(ErrorCode::ProfileLocked, OP));
                }
                if state == ProfileState::Archived {
                    return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
                }
                let rev = Uuid::parse_str(&rev_str)
                    .ok()
                    .filter(|u| u.get_version() == Some(uuid::Version::Random))
                    .ok_or_else(|| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;
                let profile_loader = ProfileLoader::parse_db(&loader_family)?;
                payload.game_version = game_version;
                payload.loader = match profile_loader {
                    ProfileLoader::Vanilla => Loader::Other("vanilla".to_owned()),
                    ProfileLoader::Fabric => Loader::Fabric,
                    ProfileLoader::Forge => Loader::Forge,
                    ProfileLoader::NeoForge => Loader::NeoForge,
                    ProfileLoader::Quilt => Loader::Quilt,
                };
                payload.loader_version = loader_version;
                Some(rev)
            }
        };

        let payload_json = serde_json::to_string(&payload)
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;
        if payload_json.len() > MAX_DRAFT_PAYLOAD_BYTES {
            return Err(AppError::invalid_request(OP));
        }

        let scope_key = scope.scope_key();
        {
            let current: Option<String> =
                sqlx::query_scalar("SELECT draft_revision FROM build_drafts WHERE scope_key = ?")
                    .bind(&scope_key)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;
            if current != expected.flatten().map(|id| id.to_string())
                || expected.flatten() == Some(draft_revision)
            {
                return Err(AppError::new(ErrorCode::PlanStale, OP));
            }
        }
        let profile_id_str = scope.profile_id().map(|id| id.as_hyphenated());
        let profile_rev_str = profile_revision.map(|u| u.hyphenated().to_string());
        let draft_rev_str = draft_revision.hyphenated().to_string();

        sqlx::query(
            "INSERT INTO build_drafts ( \
                scope_key, profile_id, profile_revision, schema_version, draft_revision, payload_json, updated_at \
             ) VALUES (?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
             ON CONFLICT(scope_key) DO UPDATE SET \
                profile_revision = excluded.profile_revision, \
                schema_version = excluded.schema_version, \
                draft_revision = excluded.draft_revision, \
                payload_json = excluded.payload_json, \
                updated_at = excluded.updated_at",
        )
        .bind(&scope_key)
        .bind(profile_id_str.as_deref())
        .bind(profile_rev_str.as_deref())
        .bind(i64::from(DRAFT_SCHEMA_VERSION))
        .bind(&draft_rev_str)
        .bind(&payload_json)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;

        let updated_at: String =
            sqlx::query_scalar("SELECT updated_at FROM build_drafts WHERE scope_key = ?")
                .bind(&scope_key)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;

        Ok(PersistentDraft {
            schema_version: payload.schema_version,
            profile_id: scope.profile_id(),
            profile_revision,
            draft_revision,
            game_version: payload.game_version,
            loader: payload.loader,
            loader_version: payload.loader_version,
            java_version: payload.java_version,
            side: payload.side,
            datapack_world: payload.datapack_world,
            selections: payload.selections,
            policy: payload.policy,
            relationship_choices: payload.relationship_choices,
            pins: payload.pins,
            removals: payload.removals,
            updated_at,
        })
    }

    pub(crate) async fn delete(&self, profile_id: Option<Uuid>) -> Result<bool, AppError> {
        const OP: &str = "delete_build_draft";
        let scope = DraftScope::from_optional_uuid(profile_id)?;
        let _profile_guard = match scope {
            DraftScope::Standalone => None,
            DraftScope::Profile(id) => Some(self.locks.try_acquire(id, OP)?),
        };

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;
        let res = sqlx::query("DELETE FROM build_drafts WHERE scope_key = ?")
            .bind(scope.scope_key())
            .execute(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DraftStorageFailed, OP))?;

        Ok(res.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests;
