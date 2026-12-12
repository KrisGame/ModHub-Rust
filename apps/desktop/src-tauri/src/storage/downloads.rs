//! SQLite durable persistence for the Download Manager queue and artifact cache
//! (`0005_downloads.sql`). Short transactions only; no network or heavy file I/O
//! inside transactions.

use modhub::{
    downloads::{
        DownloadAction, DownloadId, DownloadKind, DownloadPool, DownloadSource, DownloadState,
        FailureReason, IntegrityLevel, ValidatedDownloadRequest,
    },
    error::{AppError, ErrorCode},
    jobs::JobId,
};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

#[derive(Clone, Debug, FromRow)]
pub(crate) struct DownloadRow {
    pub(crate) id: String,
    pub(crate) parent_job_id: Option<String>,
    pub(crate) kind: String,
    pub(crate) source: String,
    pub(crate) pool: String,
    pub(crate) priority: i64,
    pub(crate) dedup_key: String,
    pub(crate) source_project_id: Option<String>,
    pub(crate) source_version_id: Option<String>,
    pub(crate) source_file_id: Option<String>,
    pub(crate) target_url: String,
    pub(crate) filename: String,
    pub(crate) state: String,
    pub(crate) bytes_downloaded: i64,
    pub(crate) expected_size: Option<i64>,
    pub(crate) total_bytes: Option<i64>,
    pub(crate) expected_sha256: Option<String>,
    pub(crate) expected_sha1: Option<String>,
    pub(crate) expected_sha512: Option<String>,
    pub(crate) actual_sha256: Option<String>,
    pub(crate) actual_sha1: Option<String>,
    pub(crate) actual_sha512: Option<String>,
    pub(crate) integrity_level: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    pub(crate) supports_range: i64,
    pub(crate) part_rel_path: Option<String>,
    pub(crate) artifact_sha256: Option<String>,
    pub(crate) retry_count: i64,
    pub(crate) next_retry_at: Option<String>,
    pub(crate) error_code: Option<String>,
    pub(crate) error_message_key: Option<String>,
    pub(crate) error_retryable: i64,
    pub(crate) failure_reason: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) completed_at: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct DownloadRecord {
    pub(crate) id: DownloadId,
    pub(crate) parent_job_id: Option<Uuid>,
    pub(crate) kind: DownloadKind,
    pub(crate) source: DownloadSource,
    pub(crate) pool: DownloadPool,
    pub(crate) priority: i32,
    pub(crate) dedup_key: String,
    pub(crate) source_project_id: Option<String>,
    pub(crate) source_version_id: Option<String>,
    pub(crate) source_file_id: Option<String>,
    pub(crate) target_url: String,
    pub(crate) filename: String,
    pub(crate) state: DownloadState,
    pub(crate) bytes_downloaded: u64,
    pub(crate) expected_size: Option<u64>,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) expected_sha256: Option<String>,
    pub(crate) expected_sha1: Option<String>,
    pub(crate) expected_sha512: Option<String>,
    pub(crate) actual_sha256: Option<String>,
    pub(crate) actual_sha1: Option<String>,
    pub(crate) actual_sha512: Option<String>,
    pub(crate) integrity_level: IntegrityLevel,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    pub(crate) supports_range: bool,
    pub(crate) part_rel_path: Option<String>,
    pub(crate) artifact_sha256: Option<String>,
    pub(crate) retry_count: u32,
    pub(crate) next_retry_at: Option<String>,
    pub(crate) error_code: Option<String>,
    pub(crate) error_message_key: Option<String>,
    pub(crate) error_retryable: bool,
    pub(crate) failure_reason: Option<FailureReason>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) completed_at: Option<String>,
}

impl TryFrom<DownloadRow> for DownloadRecord {
    type Error = AppError;

    fn try_from(row: DownloadRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::DownloadStorageFailed, "download_read");
        let id = DownloadId::parse_str(&row.id).map_err(|_| storage_err())?;
        let parent_job_id = row
            .parent_job_id
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let kind = DownloadKind::parse_db(&row.kind)?;
        let source = DownloadSource::parse_db(&row.source)?;
        let pool = DownloadPool::parse_db(&row.pool)?;
        let priority = i32::try_from(row.priority).map_err(|_| storage_err())?;
        let state = DownloadState::parse_db(&row.state)?;
        let bytes_downloaded = u64::try_from(row.bytes_downloaded).map_err(|_| storage_err())?;
        let expected_size = row
            .expected_size
            .map(u64::try_from)
            .transpose()
            .map_err(|_| storage_err())?;
        let total_bytes = row
            .total_bytes
            .map(u64::try_from)
            .transpose()
            .map_err(|_| storage_err())?;
        let integrity_level = IntegrityLevel::parse_db(&row.integrity_level)?;
        let retry_count = u32::try_from(row.retry_count).map_err(|_| storage_err())?;
        let failure_reason = match row.failure_reason.as_deref() {
            None => None,
            Some(raw) => Some(FailureReason::parse_db(raw).ok_or_else(storage_err)?),
        };

        Ok(Self {
            id,
            parent_job_id,
            kind,
            source,
            pool,
            priority,
            dedup_key: row.dedup_key,
            source_project_id: row.source_project_id,
            source_version_id: row.source_version_id,
            source_file_id: row.source_file_id,
            target_url: row.target_url,
            filename: row.filename,
            state,
            bytes_downloaded,
            expected_size,
            total_bytes,
            expected_sha256: row.expected_sha256,
            expected_sha1: row.expected_sha1,
            expected_sha512: row.expected_sha512,
            actual_sha256: row.actual_sha256,
            actual_sha1: row.actual_sha1,
            actual_sha512: row.actual_sha512,
            integrity_level,
            etag: row.etag,
            last_modified: row.last_modified,
            supports_range: row.supports_range != 0,
            part_rel_path: row.part_rel_path,
            artifact_sha256: row.artifact_sha256,
            retry_count,
            next_retry_at: row.next_retry_at,
            error_code: row.error_code,
            error_message_key: row.error_message_key,
            error_retryable: row.error_retryable != 0,
            failure_reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
            completed_at: row.completed_at,
        })
    }
}

#[derive(Clone, Debug, FromRow)]
pub(crate) struct ArtifactCacheRow {
    pub(crate) sha256: String,
    pub(crate) sha1: Option<String>,
    pub(crate) sha512: Option<String>,
    pub(crate) size_bytes: i64,
    pub(crate) integrity_level: String,
    pub(crate) source: String,
    pub(crate) rel_path: String,
    pub(crate) pin_count: i64,
    pub(crate) last_accessed_at: String,
    pub(crate) created_at: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct ArtifactCacheRecord {
    pub(crate) sha256: String,
    pub(crate) sha1: Option<String>,
    pub(crate) sha512: Option<String>,
    pub(crate) size_bytes: u64,
    pub(crate) integrity_level: IntegrityLevel,
    pub(crate) source: DownloadSource,
    pub(crate) rel_path: String,
    pub(crate) pin_count: u64,
    pub(crate) last_accessed_at: String,
    pub(crate) created_at: String,
}

impl TryFrom<ArtifactCacheRow> for ArtifactCacheRecord {
    type Error = AppError;

    fn try_from(row: ArtifactCacheRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::DownloadStorageFailed, "cache_read");
        let size_bytes = u64::try_from(row.size_bytes).map_err(|_| storage_err())?;
        let pin_count = u64::try_from(row.pin_count).map_err(|_| storage_err())?;
        Ok(Self {
            sha256: row.sha256,
            sha1: row.sha1,
            sha512: row.sha512,
            size_bytes,
            integrity_level: IntegrityLevel::parse_db(&row.integrity_level)?,
            source: DownloadSource::parse_db(&row.source)?,
            rel_path: row.rel_path,
            pin_count,
            last_accessed_at: row.last_accessed_at,
            created_at: row.created_at,
        })
    }
}

const SELECT_BY_ID: &str = "\
    SELECT id, parent_job_id, kind, source, pool, priority, dedup_key, \
    source_project_id, source_version_id, source_file_id, target_url, filename, \
    state, bytes_downloaded, expected_size, total_bytes, \
    expected_sha256, expected_sha1, expected_sha512, \
    actual_sha256, actual_sha1, actual_sha512, integrity_level, \
    etag, last_modified, supports_range, part_rel_path, artifact_sha256, \
    retry_count, next_retry_at, error_code, error_message_key, error_retryable, failure_reason, \
    created_at, updated_at, completed_at \
    FROM downloads WHERE id = ?";

#[allow(dead_code)]
const SELECT_ACTIVE_BY_DEDUP: &str = "\
    SELECT id, parent_job_id, kind, source, pool, priority, dedup_key, \
    source_project_id, source_version_id, source_file_id, target_url, filename, \
    state, bytes_downloaded, expected_size, total_bytes, \
    expected_sha256, expected_sha1, expected_sha512, \
    actual_sha256, actual_sha1, actual_sha512, integrity_level, \
    etag, last_modified, supports_range, part_rel_path, artifact_sha256, \
    retry_count, next_retry_at, error_code, error_message_key, error_retryable, failure_reason, \
    created_at, updated_at, completed_at \
    FROM downloads WHERE dedup_key = ? AND state NOT IN ('completed', 'cancelled', 'failed', 'waiting_for_user')";

const SELECT_NEXT_QUEUED: &str = "\
    SELECT id, parent_job_id, kind, source, pool, priority, dedup_key, \
    source_project_id, source_version_id, source_file_id, target_url, filename, \
    state, bytes_downloaded, expected_size, total_bytes, \
    expected_sha256, expected_sha1, expected_sha512, \
    actual_sha256, actual_sha1, actual_sha512, integrity_level, \
    etag, last_modified, supports_range, part_rel_path, artifact_sha256, \
    retry_count, next_retry_at, error_code, error_message_key, error_retryable, failure_reason, \
    created_at, updated_at, completed_at \
    FROM downloads WHERE state = 'queued' AND pool = ? \
    ORDER BY priority DESC, created_at ASC, id ASC LIMIT 1";

const SELECT_UNFINISHED: &str = "\
    SELECT id, parent_job_id, kind, source, pool, priority, dedup_key, \
    source_project_id, source_version_id, source_file_id, target_url, filename, \
    state, bytes_downloaded, expected_size, total_bytes, \
    expected_sha256, expected_sha1, expected_sha512, \
    actual_sha256, actual_sha1, actual_sha512, integrity_level, \
    etag, last_modified, supports_range, part_rel_path, artifact_sha256, \
    retry_count, next_retry_at, error_code, error_message_key, error_retryable, failure_reason, \
    created_at, updated_at, completed_at \
    FROM downloads WHERE state NOT IN ('completed', 'cancelled', 'failed') \
    ORDER BY created_at ASC, id ASC";

#[allow(dead_code)]
const SELECT_CACHE_BY_SHA256: &str = "\
    SELECT sha256, sha1, sha512, size_bytes, integrity_level, source, rel_path, \
    pin_count, last_accessed_at, created_at FROM artifact_cache WHERE sha256 = ?";

#[allow(dead_code)]
const SELECT_CACHE_BY_SHA512: &str = "\
    SELECT sha256, sha1, sha512, size_bytes, integrity_level, source, rel_path, \
    pin_count, last_accessed_at, created_at FROM artifact_cache WHERE sha512 = ? LIMIT 1";

#[allow(dead_code)]
const SELECT_CACHE_BY_SHA1: &str = "\
    SELECT sha256, sha1, sha512, size_bytes, integrity_level, source, rel_path, \
    pin_count, last_accessed_at, created_at FROM artifact_cache WHERE sha1 = ? LIMIT 1";

const SELECT_CACHE_LRU: &str = "\
    SELECT sha256, sha1, sha512, size_bytes, integrity_level, source, rel_path, \
    pin_count, last_accessed_at, created_at FROM artifact_cache \
    ORDER BY pin_count ASC, last_accessed_at ASC, created_at ASC, sha256 ASC";

#[derive(Clone)]
pub(crate) struct DownloadStore {
    pool: SqlitePool,
}

#[allow(dead_code)]
impl DownloadStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn get(&self, id: DownloadId) -> Result<DownloadRecord, AppError> {
        let row: Option<DownloadRow> = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_get"))?;
        let row = row.ok_or_else(|| AppError::new(ErrorCode::DownloadNotFound, "download_get"))?;
        row.try_into()
    }

    pub(crate) async fn list_all(&self) -> Result<Vec<DownloadRecord>, AppError> {
        let rows: Vec<DownloadRow> =
            sqlx::query_as("SELECT * FROM downloads ORDER BY created_at ASC, id ASC")
                .fetch_all(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_list"))?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn list_activity(&self) -> Result<Vec<DownloadRecord>, AppError> {
        let rows: Vec<DownloadRow> = sqlx::query_as(
            "SELECT * FROM downloads WHERE state NOT IN ('completed', 'cancelled', 'failed')
             OR id IN (
                SELECT id FROM downloads WHERE state IN ('completed', 'cancelled', 'failed')
                ORDER BY updated_at DESC, id DESC LIMIT 64
             ) ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_list"))?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn find_active_by_dedup_key(
        &self,
        dedup_key: &str,
    ) -> Result<Option<DownloadRecord>, AppError> {
        let row: Option<DownloadRow> = sqlx::query_as(SELECT_ACTIVE_BY_DEDUP)
            .bind(dedup_key)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_lookup"))?;
        row.map(TryInto::try_into).transpose()
    }

    pub(crate) async fn enqueue_or_join(
        &self,
        req: &ValidatedDownloadRequest,
        max_queue_items: usize,
    ) -> Result<(DownloadRecord, bool), AppError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;

        if let Some(existing) = sqlx::query_as::<_, DownloadRow>(SELECT_ACTIVE_BY_DEDUP)
            .bind(&req.dedup_key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?
        {
            tx.commit()
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;
            return Ok((existing.try_into()?, true));
        }

        let active_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM downloads WHERE state NOT IN ('completed', 'cancelled', 'failed')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;
        if active_count >= max_queue_items as i64 {
            return Err(AppError::new(
                ErrorCode::DownloadCapacity,
                "download_enqueue",
            ));
        }

        let id = DownloadId::generate();
        let part_rel = id.part_rel_path();
        let expected_size = req
            .expected_size
            .map(i64::try_from)
            .transpose()
            .map_err(|_| AppError::invalid_request("download_enqueue"))?;

        sqlx::query(
            "INSERT INTO downloads (
                id, parent_job_id, kind, source, pool, priority, dedup_key,
                source_project_id, source_version_id, source_file_id, target_url, filename,
                state, bytes_downloaded, expected_size, total_bytes,
                expected_sha256, expected_sha1, expected_sha512,
                part_rel_path
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id.as_hyphenated())
        .bind(req.parent_job_id.map(|u| u.hyphenated().to_string()))
        .bind(req.kind.as_str())
        .bind(req.source.as_str())
        .bind(req.pool.as_str())
        .bind(i64::from(req.priority))
        .bind(&req.dedup_key)
        .bind(&req.source_project_id)
        .bind(&req.source_version_id)
        .bind(&req.source_file_id)
        .bind(req.target_url.as_str())
        .bind(&req.filename)
        .bind(expected_size)
        .bind(expected_size)
        .bind(&req.expected_hashes.sha256)
        .bind(&req.expected_hashes.sha1)
        .bind(&req.expected_hashes.sha512)
        .bind(&part_rel)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;

        let row: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_enqueue"))?;
        Ok((row.try_into()?, false))
    }

    pub(crate) async fn delete_unstarted_queued(&self, id: DownloadId) -> Result<(), AppError> {
        sqlx::query("DELETE FROM downloads WHERE id = ? AND state = 'queued'")
            .bind(id.as_hyphenated())
            .execute(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_rollback"))?;
        Ok(())
    }

    pub(crate) async fn restore_terminal_state(
        &self,
        id: DownloadId,
        previous: &DownloadRecord,
    ) -> Result<(), AppError> {
        sqlx::query(
            "UPDATE downloads SET
                state = ?,
                retry_count = ?,
                error_code = ?,
                error_message_key = ?,
                error_retryable = ?,
                failure_reason = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ? AND state = 'queued'",
        )
        .bind(previous.state.as_str())
        .bind(i64::from(previous.retry_count))
        .bind(&previous.error_code)
        .bind(&previous.error_message_key)
        .bind(i64::from(previous.error_retryable))
        .bind(previous.failure_reason.map(|r| r.as_str()))
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_rollback"))?;
        Ok(())
    }

    pub(crate) async fn record_cache_hit_completed(
        &self,
        req: &ValidatedDownloadRequest,
        cache: &ArtifactCacheRecord,
    ) -> Result<Option<DownloadRecord>, AppError> {
        let mut tx =
            self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(|_| {
                AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit")
            })?;

        let still_cached: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM artifact_cache WHERE sha256 = ?")
                .bind(&cache.sha256)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| {
                    AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit")
                })?;
        if still_cached.is_none() {
            tx.commit().await.map_err(|_| {
                AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit")
            })?;
            return Ok(None);
        }

        let id = DownloadId::generate();
        let total_bytes = i64::try_from(cache.size_bytes)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit"))?;
        let expected_size = req
            .expected_size
            .map(i64::try_from)
            .transpose()
            .map_err(|_| AppError::invalid_request("download_cache_hit"))?
            .or(Some(total_bytes));

        sqlx::query(
            "INSERT INTO downloads (
                id, parent_job_id, kind, source, pool, priority, dedup_key,
                source_project_id, source_version_id, source_file_id, target_url, filename,
                state, bytes_downloaded, expected_size, total_bytes,
                expected_sha256, expected_sha1, expected_sha512,
                actual_sha256, actual_sha1, actual_sha512, integrity_level,
                artifact_sha256, completed_at
            ) VALUES (
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                'completed', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
            )",
        )
        .bind(id.as_hyphenated())
        .bind(req.parent_job_id.map(|u| u.hyphenated().to_string()))
        .bind(req.kind.as_str())
        .bind(req.source.as_str())
        .bind(req.pool.as_str())
        .bind(i64::from(req.priority))
        .bind(&req.dedup_key)
        .bind(&req.source_project_id)
        .bind(&req.source_version_id)
        .bind(&req.source_file_id)
        .bind(req.target_url.as_str())
        .bind(&req.filename)
        .bind(total_bytes)
        .bind(expected_size)
        .bind(total_bytes)
        .bind(&req.expected_hashes.sha256)
        .bind(&req.expected_hashes.sha1)
        .bind(&req.expected_hashes.sha512)
        .bind(&cache.sha256)
        .bind(&cache.sha1)
        .bind(&cache.sha512)
        .bind(IntegrityLevel::VerifiedExpectedHash.as_str())
        .bind(&cache.sha256)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit"))?;

        sqlx::query(
            "UPDATE artifact_cache SET last_accessed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE sha256 = ?",
        )
        .bind(&cache.sha256)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit"))?;

        let row: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cache_hit"))?;
        Ok(Some(row.try_into()?))
    }

    pub(crate) async fn claim_next_queued(
        &self,
        pool: DownloadPool,
    ) -> Result<Option<DownloadRecord>, AppError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?;
        let Some(row) = sqlx::query_as::<_, DownloadRow>(SELECT_NEXT_QUEUED)
            .bind(pool.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?
        else {
            tx.commit()
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?;
            return Ok(None);
        };

        sqlx::query(
            "UPDATE downloads SET state = 'preparing', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND state = 'queued'",
        )
        .bind(&row.id)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?;

        let updated: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(&row.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_claim"))?;
        Ok(Some(updated.try_into()?))
    }

    pub(crate) async fn has_runnable_or_active(&self) -> Result<(bool, bool), AppError> {
        let queued: i64 =
            sqlx::query_scalar("SELECT count(*) FROM downloads WHERE state = 'queued'")
                .fetch_one(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_count"))?;
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM downloads WHERE state IN ('preparing', 'downloading', 'verifying', 'staged', 'committing', 'retry_wait', 'recovering')",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_count"))?;
        Ok((queued > 0, active > 0))
    }

    pub(crate) async fn transition_state(
        &self,
        id: DownloadId,
        next: DownloadState,
    ) -> Result<DownloadRecord, AppError> {
        let mut tx =
            self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(|_| {
                AppError::new(ErrorCode::DownloadStorageFailed, "download_transition")
            })?;
        let row: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_transition"))?
            .ok_or_else(|| AppError::new(ErrorCode::DownloadNotFound, "download_transition"))?;
        let current = DownloadState::parse_db(&row.state)?;
        if !current.can_transition_to(next) {
            return Err(AppError::new(
                ErrorCode::DownloadInvalidState,
                "download_transition",
            ));
        }
        sqlx::query(
            "UPDATE downloads SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(next.as_str())
        .bind(id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_transition"))?;
        let updated: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_transition"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_transition"))?;
        updated.try_into()
    }

    pub(crate) async fn update_http_metadata_and_progress(
        &self,
        id: DownloadId,
        bytes_downloaded: u64,
        total_bytes: Option<u64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        supports_range: bool,
    ) -> Result<(), AppError> {
        let bytes = i64::try_from(bytes_downloaded)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_progress"))?;
        let total = total_bytes
            .map(i64::try_from)
            .transpose()
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_progress"))?;
        sqlx::query(
            "UPDATE downloads SET
                bytes_downloaded = ?,
                total_bytes = COALESCE(?, total_bytes),
                etag = ?,
                last_modified = ?,
                supports_range = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(bytes)
        .bind(total)
        .bind(etag)
        .bind(last_modified)
        .bind(i64::from(supports_range))
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_progress"))?;
        Ok(())
    }

    pub(crate) async fn reset_partial_metadata(&self, id: DownloadId) -> Result<(), AppError> {
        sqlx::query(
            "UPDATE downloads SET
                bytes_downloaded = 0,
                etag = NULL,
                last_modified = NULL,
                supports_range = 0,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_reset_part"))?;
        Ok(())
    }

    pub(crate) async fn set_retry_wait(
        &self,
        id: DownloadId,
        retry_count: u32,
        next_retry_at: Option<&str>,
        reason: FailureReason,
    ) -> Result<DownloadRecord, AppError> {
        sqlx::query(
            "UPDATE downloads SET
                state = 'retry_wait',
                retry_count = ?,
                next_retry_at = ?,
                failure_reason = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(i64::from(retry_count))
        .bind(next_retry_at)
        .bind(reason.as_str())
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry_wait"))?;
        self.get(id).await
    }

    pub(crate) async fn mark_failed(
        &self,
        id: DownloadId,
        code: ErrorCode,
        message_key: &'static str,
        retryable: bool,
        reason: FailureReason,
        retry_count: u32,
    ) -> Result<DownloadRecord, AppError> {
        sqlx::query(
            "UPDATE downloads SET
                state = 'failed',
                retry_count = ?,
                next_retry_at = NULL,
                error_code = ?,
                error_message_key = ?,
                error_retryable = ?,
                failure_reason = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(i64::from(retry_count))
        .bind(code.label())
        .bind(message_key)
        .bind(i64::from(retryable))
        .bind(reason.as_str())
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_fail"))?;
        self.get(id).await
    }

    pub(crate) async fn mark_cancelled(&self, id: DownloadId) -> Result<DownloadRecord, AppError> {
        sqlx::query(
            "UPDATE downloads SET
                state = 'cancelled',
                next_retry_at = NULL,
                error_code = NULL,
                error_message_key = NULL,
                error_retryable = 0,
                failure_reason = 'cancelled',
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_cancel"))?;
        self.get(id).await
    }

    pub(crate) async fn retry_terminal(
        &self,
        id: DownloadId,
        max_queue_items: usize,
    ) -> Result<DownloadRecord, AppError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?;
        let row: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?
            .ok_or_else(|| AppError::new(ErrorCode::DownloadNotFound, "download_retry"))?;
        let current = DownloadState::parse_db(&row.state)?;
        if !current
            .available_actions(row.error_retryable != 0)
            .contains(&DownloadAction::Retry)
            || sqlx::query_as::<_, DownloadRow>(SELECT_ACTIVE_BY_DEDUP)
                .bind(&row.dedup_key)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?
                .is_some()
        {
            return Err(AppError::new(
                ErrorCode::DownloadInvalidState,
                "download_retry",
            ));
        }
        let active_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM downloads WHERE state NOT IN ('completed', 'cancelled', 'failed')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?;
        if active_count >= max_queue_items as i64 {
            return Err(AppError::new(ErrorCode::DownloadCapacity, "download_retry"));
        }
        sqlx::query(
            "UPDATE downloads SET
                state = 'queued',
                retry_count = 0,
                next_retry_at = NULL,
                error_code = NULL,
                error_message_key = NULL,
                error_retryable = 0,
                failure_reason = NULL,
                part_rel_path = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(id.part_rel_path())
        .bind(id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?;
        let updated: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_retry"))?;
        updated.try_into()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_completed_and_upsert_cache(
        &self,
        id: DownloadId,
        source: DownloadSource,
        size_bytes: u64,
        actual_sha256: &str,
        actual_sha1: &str,
        actual_sha512: &str,
        integrity_level: IntegrityLevel,
        cache_rel_path: &str,
    ) -> Result<DownloadRecord, AppError> {
        self.commit_completed_and_upsert_cache_with_pin(
            id,
            source,
            size_bytes,
            actual_sha256,
            actual_sha1,
            actual_sha512,
            integrity_level,
            cache_rel_path,
            0,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_completed_and_upsert_cache_with_pin(
        &self,
        id: DownloadId,
        source: DownloadSource,
        size_bytes: u64,
        actual_sha256: &str,
        actual_sha1: &str,
        actual_sha512: &str,
        integrity_level: IntegrityLevel,
        cache_rel_path: &str,
        pin_delta: usize,
    ) -> Result<DownloadRecord, AppError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;
        let size_i64 = i64::try_from(size_bytes)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;
        let pin_i64 = i64::try_from(pin_delta)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;

        sqlx::query(
            "INSERT INTO artifact_cache (
                sha256, sha1, sha512, size_bytes, integrity_level, source, rel_path, pin_count
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(sha256) DO UPDATE SET
                sha1 = COALESCE(excluded.sha1, artifact_cache.sha1),
                sha512 = COALESCE(excluded.sha512, artifact_cache.sha512),
                size_bytes = excluded.size_bytes,
                integrity_level = CASE
                    WHEN artifact_cache.integrity_level = 'verified_expected_hash'
                         OR excluded.integrity_level = 'verified_expected_hash'
                    THEN 'verified_expected_hash'
                    ELSE 'local_fingerprint_only'
                END,
                rel_path = excluded.rel_path,
                pin_count = artifact_cache.pin_count + excluded.pin_count,
                last_accessed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        )
        .bind(actual_sha256)
        .bind(actual_sha1)
        .bind(actual_sha512)
        .bind(size_i64)
        .bind(integrity_level.as_str())
        .bind(source.as_str())
        .bind(cache_rel_path)
        .bind(pin_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;

        sqlx::query(
            "UPDATE downloads SET
                state = 'completed',
                bytes_downloaded = ?,
                total_bytes = ?,
                actual_sha256 = ?,
                actual_sha1 = ?,
                actual_sha512 = ?,
                integrity_level = ?,
                part_rel_path = NULL,
                artifact_sha256 = ?,
                next_retry_at = NULL,
                error_code = NULL,
                error_message_key = NULL,
                error_retryable = 0,
                failure_reason = NULL,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?",
        )
        .bind(size_i64)
        .bind(size_i64)
        .bind(actual_sha256)
        .bind(actual_sha1)
        .bind(actual_sha512)
        .bind(integrity_level.as_str())
        .bind(actual_sha256)
        .bind(id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;

        let row: DownloadRow = sqlx::query_as(SELECT_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;
        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_commit"))?;
        row.try_into()
    }

    pub(crate) async fn list_unfinished_for_recovery(
        &self,
    ) -> Result<Vec<DownloadRecord>, AppError> {
        let rows: Vec<DownloadRow> = sqlx::query_as(SELECT_UNFINISHED)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_recover"))?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn apply_recovery_state(
        &self,
        id: DownloadId,
        next_state: DownloadState,
        bytes_downloaded: u64,
        keep_validators: bool,
    ) -> Result<(), AppError> {
        let bytes = i64::try_from(bytes_downloaded)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_recover"))?;
        if keep_validators {
            sqlx::query(
                "UPDATE downloads SET
                    state = ?,
                    bytes_downloaded = ?,
                    next_retry_at = NULL,
                    part_rel_path = ?,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?",
            )
            .bind(next_state.as_str())
            .bind(bytes)
            .bind(id.part_rel_path())
            .bind(id.as_hyphenated())
            .execute(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_recover"))?;
        } else {
            sqlx::query(
                "UPDATE downloads SET
                    state = ?,
                    bytes_downloaded = 0,
                    etag = NULL,
                    last_modified = NULL,
                    supports_range = 0,
                    next_retry_at = NULL,
                    part_rel_path = ?,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?",
            )
            .bind(next_state.as_str())
            .bind(id.part_rel_path())
            .bind(id.as_hyphenated())
            .execute(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "download_recover"))?;
        }
        Ok(())
    }

    pub(crate) async fn find_cache_candidate(
        &self,
        sha256: Option<&str>,
        sha512: Option<&str>,
        sha1: Option<&str>,
    ) -> Result<Option<ArtifactCacheRecord>, AppError> {
        if let Some(h) = sha256
            && let Some(row) = sqlx::query_as::<_, ArtifactCacheRow>(SELECT_CACHE_BY_SHA256)
                .bind(h)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_lookup"))?
        {
            return Ok(Some(row.try_into()?));
        }
        if let Some(h) = sha512
            && let Some(row) = sqlx::query_as::<_, ArtifactCacheRow>(SELECT_CACHE_BY_SHA512)
                .bind(h)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_lookup"))?
        {
            return Ok(Some(row.try_into()?));
        }
        if let Some(h) = sha1
            && let Some(row) = sqlx::query_as::<_, ArtifactCacheRow>(SELECT_CACHE_BY_SHA1)
                .bind(h)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_lookup"))?
        {
            return Ok(Some(row.try_into()?));
        }
        Ok(None)
    }

    pub(crate) async fn remove_cache_entry(&self, sha256: &str) -> Result<(), AppError> {
        sqlx::query("DELETE FROM artifact_cache WHERE sha256 = ?")
            .bind(sha256)
            .execute(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_delete"))?;
        Ok(())
    }

    pub(crate) async fn list_cache_lru(&self) -> Result<Vec<ArtifactCacheRecord>, AppError> {
        let rows: Vec<ArtifactCacheRow> = sqlx::query_as(SELECT_CACHE_LRU)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_list"))?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn total_cache_bytes(&self) -> Result<u64, AppError> {
        let total: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM artifact_cache")
                .fetch_one(&self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_total"))?;
        u64::try_from(total)
            .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_total"))
    }

    pub(crate) async fn set_cache_pin(&self, sha256: &str, delta: i64) -> Result<(), AppError> {
        let updated = sqlx::query(
            "UPDATE artifact_cache SET pin_count = MAX(0, pin_count + ?) WHERE sha256 = ?",
        )
        .bind(delta)
        .bind(sha256)
        .execute(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::DownloadStorageFailed, "cache_pin"))?;
        if delta > 0 && updated.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::DownloadNotFound, "cache_pin"));
        }
        Ok(())
    }

    pub(crate) async fn reconcile_unpinned_cache(
        &self,
        active_pinned_sha256s: &[String],
    ) -> Result<usize, AppError> {
        const OP: &str = "cache_pin_reconcile";
        let storage_err = || AppError::new(ErrorCode::DownloadStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let rows: Vec<String> =
            sqlx::query_scalar("SELECT sha256 FROM artifact_cache WHERE pin_count > 0")
                .fetch_all(&mut *tx)
                .await
                .map_err(|_| storage_err())?;

        let mut cleared = 0usize;
        for sha in rows {
            if active_pinned_sha256s
                .iter()
                .any(|active| active.eq_ignore_ascii_case(&sha))
            {
                continue;
            }
            sqlx::query("UPDATE artifact_cache SET pin_count = 0 WHERE sha256 = ?")
                .bind(&sha)
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_err())?;
            cleared += 1;
        }
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(cleared)
    }

    pub(crate) async fn cancel_downloads_for_aborted_install(
        &self,
        download_ids: &[DownloadId],
        parent_job_id: Option<JobId>,
    ) -> Result<Vec<DownloadId>, AppError> {
        const OP: &str = "download_abort_install_cleanup";
        let storage_err = || AppError::new(ErrorCode::DownloadStorageFailed, OP);
        if download_ids.is_empty() && parent_job_id.is_none() {
            return Ok(Vec::new());
        }

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let mut cancelled_ids = Vec::new();
        for dl_id in download_ids {
            let res = sqlx::query(
                "UPDATE downloads SET
                    state = 'cancelled',
                    next_retry_at = NULL,
                    part_rel_path = NULL,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                    completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?
                   AND state NOT IN ('completed', 'cancelled', 'failed')",
            )
            .bind(dl_id.as_hyphenated())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
            if res.rows_affected() > 0 {
                cancelled_ids.push(*dl_id);
            }
        }

        if let Some(job_id) = parent_job_id {
            let job_str = job_id.hyphenated().to_string();
            let extra_rows: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM downloads
                 WHERE parent_job_id = ?
                   AND state NOT IN ('completed', 'cancelled', 'failed')",
            )
            .bind(&job_str)
            .fetch_all(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
            sqlx::query(
                "UPDATE downloads SET
                    state = 'cancelled',
                    next_retry_at = NULL,
                    part_rel_path = NULL,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                    completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE parent_job_id = ?
                   AND state NOT IN ('completed', 'cancelled', 'failed')",
            )
            .bind(&job_str)
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
            for raw_id in extra_rows {
                if let Ok(dl_id) = DownloadId::parse_str(&raw_id)
                    && !cancelled_ids.contains(&dl_id)
                {
                    cancelled_ids.push(dl_id);
                }
            }
        }

        tx.commit().await.map_err(|_| storage_err())?;
        Ok(cancelled_ids)
    }
}
