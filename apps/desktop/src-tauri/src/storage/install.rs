//! Durable SQLite persistence for the transactional installation journal
//! (`0006_install_transactions.sql`) and coordinated profile commit/recovery
//! boundary. Short `BEGIN IMMEDIATE` transactions only; no network or heavy
//! filesystem I/O inside transactions.

use modhub::{
    dependencies::resolver::preview::{InstalledOrigin, PinMode},
    downloads::{DownloadId, IntegrityLevel},
    error::{AppError, ErrorCode},
    install::{
        CommitStage, INSTALL_JOURNAL_SCHEMA_VERSION, InstallBlockedReason, InstallOpAction,
        InstallOpState, InstallTransactionId, InstallTransactionState, RecoveryDiagnosticCode,
    },
    jobs::JobId,
    lockfile::LockfileProvenance,
    profiles::{ProfileId, ProfileLoader, ProfileState},
    providers::{ContentKind, FileId, ProjectId, VersionId},
    updates::ProfileBackupSummary,
};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

#[allow(dead_code)]
#[derive(Clone, Debug, FromRow)]
struct TransactionRow {
    id: String,
    schema_version: i64,
    profile_id: String,
    job_id: Option<String>,
    source_revision: String,
    target_revision: String,
    source_profile_state: String,
    plan_revision: String,
    plan_fingerprint: String,
    datapack_world: Option<String>,
    state: String,
    commit_stage: String,
    lockfile_committed: i64,
    sqlite_committed: i64,
    lockfile_had_previous: i64,
    lockfile_backup_rel_path: Option<String>,
    lockfile_backup_sha256: Option<String>,
    error_code: Option<String>,
    error_message_key: Option<String>,
    blocked_reason_json: Option<String>,
    created_at: String,
    updated_at: String,
    completed_at: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct InstallTransactionRecord {
    pub(crate) id: InstallTransactionId,
    pub(crate) schema_version: u32,
    pub(crate) profile_id: ProfileId,
    pub(crate) job_id: Option<JobId>,
    pub(crate) source_revision: Uuid,
    pub(crate) target_revision: Uuid,
    pub(crate) source_profile_state: ProfileState,
    pub(crate) plan_revision: Uuid,
    pub(crate) plan_fingerprint: String,
    pub(crate) datapack_world: Option<String>,
    pub(crate) state: InstallTransactionState,
    pub(crate) commit_stage: CommitStage,
    pub(crate) lockfile_committed: bool,
    pub(crate) sqlite_committed: bool,
    pub(crate) lockfile_had_previous: bool,
    pub(crate) lockfile_backup_rel_path: Option<String>,
    pub(crate) lockfile_backup_sha256: Option<String>,
    pub(crate) error_code: Option<ErrorCode>,
    pub(crate) error_message_key: Option<String>,
    pub(crate) blocked_reason: Option<InstallBlockedReason>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) completed_at: Option<String>,
}

impl TryFrom<TransactionRow> for InstallTransactionRecord {
    type Error = AppError;

    fn try_from(row: TransactionRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read");
        let schema_version = u32::try_from(row.schema_version).map_err(|_| storage_err())?;
        if schema_version != INSTALL_JOURNAL_SCHEMA_VERSION {
            return Err(storage_err());
        }
        let id = InstallTransactionId::parse_str(&row.id).map_err(|_| storage_err())?;
        let profile_id = ProfileId::parse_str(&row.profile_id).map_err(|_| storage_err())?;
        let job_id = row
            .job_id
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let source_revision = Uuid::parse_str(&row.source_revision).map_err(|_| storage_err())?;
        let target_revision = Uuid::parse_str(&row.target_revision).map_err(|_| storage_err())?;
        let source_profile_state = ProfileState::parse_db(&row.source_profile_state)?;
        let plan_revision = Uuid::parse_str(&row.plan_revision).map_err(|_| storage_err())?;
        let state = InstallTransactionState::parse_db(&row.state)?;
        let commit_stage = CommitStage::parse_db(&row.commit_stage)?;
        let error_code = row
            .error_code
            .as_deref()
            .map(|c| parse_error_code(c).ok_or_else(storage_err))
            .transpose()?;
        let blocked_reason = row
            .blocked_reason_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| storage_err())?;

        Ok(Self {
            id,
            schema_version,
            profile_id,
            job_id,
            source_revision,
            target_revision,
            source_profile_state,
            plan_revision,
            plan_fingerprint: row.plan_fingerprint,
            datapack_world: row.datapack_world,
            state,
            commit_stage,
            lockfile_committed: row.lockfile_committed != 0,
            sqlite_committed: row.sqlite_committed != 0,
            lockfile_had_previous: row.lockfile_had_previous != 0,
            lockfile_backup_rel_path: row.lockfile_backup_rel_path,
            lockfile_backup_sha256: row.lockfile_backup_sha256,
            error_code,
            error_message_key: row.error_message_key,
            blocked_reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
            completed_at: row.completed_at,
        })
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, FromRow)]
struct OpRow {
    tx_id: String,
    op_index: i64,
    action_kind: String,
    op_state: String,
    content_kind: String,
    target_project_json: Option<String>,
    target_version_json: Option<String>,
    target_file_id_json: Option<String>,
    target_version_number: Option<String>,
    target_provenance_json: Option<String>,
    installed_entry_id: Option<String>,
    installed_origin: Option<String>,
    installed_pin: Option<String>,
    explicit: i64,
    source_rel_path: Option<String>,
    target_rel_path: Option<String>,
    staged_rel_path: Option<String>,
    backup_rel_path: Option<String>,
    download_id: Option<String>,
    expected_size: Option<i64>,
    expected_sha256: Option<String>,
    expected_sha1: Option<String>,
    expected_sha512: Option<String>,
    actual_size: Option<i64>,
    actual_sha256: Option<String>,
    actual_sha1: Option<String>,
    actual_sha512: Option<String>,
    integrity_level: Option<String>,
    backup_size: Option<i64>,
    backup_sha256: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct InstallOpRecord {
    pub(crate) tx_id: InstallTransactionId,
    pub(crate) op_index: usize,
    pub(crate) action_kind: InstallOpAction,
    pub(crate) op_state: InstallOpState,
    pub(crate) content_kind: ContentKind,
    pub(crate) target_project: Option<ProjectId>,
    pub(crate) target_version: Option<VersionId>,
    pub(crate) target_file_id: Option<FileId>,
    pub(crate) target_version_number: Option<String>,
    pub(crate) target_provenance: Option<LockfileProvenance>,
    pub(crate) installed_entry_id: Option<String>,
    pub(crate) installed_origin: Option<InstalledOrigin>,
    pub(crate) installed_pin: Option<PinMode>,
    pub(crate) explicit: bool,
    pub(crate) source_rel_path: Option<String>,
    pub(crate) target_rel_path: Option<String>,
    pub(crate) staged_rel_path: Option<String>,
    pub(crate) backup_rel_path: Option<String>,
    pub(crate) download_id: Option<DownloadId>,
    pub(crate) expected_size: Option<u64>,
    pub(crate) expected_sha256: Option<String>,
    pub(crate) expected_sha1: Option<String>,
    pub(crate) expected_sha512: Option<String>,
    pub(crate) actual_size: Option<u64>,
    pub(crate) actual_sha256: Option<String>,
    pub(crate) actual_sha1: Option<String>,
    pub(crate) actual_sha512: Option<String>,
    pub(crate) integrity_level: Option<IntegrityLevel>,
    pub(crate) backup_size: Option<u64>,
    pub(crate) backup_sha256: Option<String>,
}

impl TryFrom<OpRow> for InstallOpRecord {
    type Error = AppError;

    fn try_from(row: OpRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read");
        let tx_id = InstallTransactionId::parse_str(&row.tx_id).map_err(|_| storage_err())?;
        let op_index = usize::try_from(row.op_index).map_err(|_| storage_err())?;
        let action_kind = InstallOpAction::parse_db(&row.action_kind)?;
        let op_state = InstallOpState::parse_db(&row.op_state)?;
        let content_kind = parse_content_kind(&row.content_kind);
        let target_project = row
            .target_project_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let target_version = row
            .target_version_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let target_file_id = row
            .target_file_id_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let target_provenance = row
            .target_provenance_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let installed_origin = row
            .installed_origin
            .as_deref()
            .map(|v| match v {
                "managed" => Ok(InstalledOrigin::Managed),
                "manual" => Ok(InstalledOrigin::Manual),
                "unknown" => Ok(InstalledOrigin::Unknown),
                _ => Err(storage_err()),
            })
            .transpose()?;
        let installed_pin = row
            .installed_pin
            .as_deref()
            .map(|v| match v {
                "none" => Ok(PinMode::None),
                "version" => Ok(PinMode::Version),
                "file" => Ok(PinMode::File),
                _ => Err(storage_err()),
            })
            .transpose()?;
        let download_id = row
            .download_id
            .as_deref()
            .map(DownloadId::parse_str)
            .transpose()
            .map_err(|_| storage_err())?;
        let expected_size = row
            .expected_size
            .map(u64::try_from)
            .transpose()
            .map_err(|_| storage_err())?;
        let actual_size = row
            .actual_size
            .map(u64::try_from)
            .transpose()
            .map_err(|_| storage_err())?;
        let backup_size = row
            .backup_size
            .map(u64::try_from)
            .transpose()
            .map_err(|_| storage_err())?;
        let integrity_level = row
            .integrity_level
            .as_deref()
            .map(IntegrityLevel::parse_db)
            .transpose()?;

        Ok(Self {
            tx_id,
            op_index,
            action_kind,
            op_state,
            content_kind,
            target_project,
            target_version,
            target_file_id,
            target_version_number: row.target_version_number,
            target_provenance,
            installed_entry_id: row.installed_entry_id,
            installed_origin,
            installed_pin,
            explicit: row.explicit != 0,
            source_rel_path: row.source_rel_path,
            target_rel_path: row.target_rel_path,
            staged_rel_path: row.staged_rel_path,
            backup_rel_path: row.backup_rel_path,
            download_id,
            expected_size,
            expected_sha256: row.expected_sha256,
            expected_sha1: row.expected_sha1,
            expected_sha512: row.expected_sha512,
            actual_size,
            actual_sha256: row.actual_sha256,
            actual_sha1: row.actual_sha1,
            actual_sha512: row.actual_sha512,
            integrity_level,
            backup_size,
            backup_sha256: row.backup_sha256,
        })
    }
}

pub(crate) struct NewInstallOp {
    pub(crate) op_index: usize,
    pub(crate) action_kind: InstallOpAction,
    pub(crate) content_kind: ContentKind,
    pub(crate) target_project: Option<ProjectId>,
    pub(crate) target_version: Option<VersionId>,
    pub(crate) target_file_id: Option<FileId>,
    pub(crate) target_version_number: Option<String>,
    pub(crate) target_provenance: Option<LockfileProvenance>,
    pub(crate) installed_entry_id: Option<String>,
    pub(crate) installed_origin: Option<InstalledOrigin>,
    pub(crate) installed_pin: Option<PinMode>,
    pub(crate) explicit: bool,
    pub(crate) source_rel_path: Option<String>,
    pub(crate) target_rel_path: Option<String>,
    pub(crate) expected_size: Option<u64>,
    pub(crate) expected_sha256: Option<String>,
    pub(crate) expected_sha1: Option<String>,
    pub(crate) expected_sha512: Option<String>,
}

pub(crate) struct OpArtifactReady<'a> {
    pub(crate) download_id: Option<DownloadId>,
    pub(crate) actual_size: u64,
    pub(crate) actual_sha256: &'a str,
    pub(crate) actual_sha1: &'a str,
    pub(crate) actual_sha512: &'a str,
    pub(crate) integrity_level: IntegrityLevel,
}

pub(crate) struct NewInstallTransaction {
    pub(crate) id: InstallTransactionId,
    pub(crate) profile_id: ProfileId,
    pub(crate) job_id: Option<JobId>,
    pub(crate) source_revision: Uuid,
    pub(crate) target_revision: Uuid,
    pub(crate) source_profile_state: ProfileState,
    pub(crate) plan_revision: Uuid,
    pub(crate) plan_fingerprint: String,
    pub(crate) datapack_world: Option<String>,
    pub(crate) ops: Vec<NewInstallOp>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct TransactionMigrationRecord {
    pub(crate) tx_id: InstallTransactionId,
    pub(crate) backup_id: Uuid,
    pub(crate) source_game_version: String,
    pub(crate) source_loader: ProfileLoader,
    pub(crate) source_loader_version: Option<String>,
    pub(crate) target_game_version: String,
    pub(crate) target_loader: ProfileLoader,
    pub(crate) target_loader_version: Option<String>,
    pub(crate) backup_manifest_rel_path: Option<String>,
    pub(crate) backup_manifest_sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct NewTransactionMigration {
    pub(crate) backup_id: Uuid,
    pub(crate) source_game_version: String,
    pub(crate) source_loader: ProfileLoader,
    pub(crate) source_loader_version: Option<String>,
    pub(crate) target_game_version: String,
    pub(crate) target_loader: ProfileLoader,
    pub(crate) target_loader_version: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct NewProfileBackup<'a> {
    pub(crate) id: Uuid,
    pub(crate) profile_id: ProfileId,
    pub(crate) tx_id: Option<InstallTransactionId>,
    pub(crate) profile_revision: Uuid,
    pub(crate) reason: &'a str,
    pub(crate) source_game_version: &'a str,
    pub(crate) source_loader: ProfileLoader,
    pub(crate) source_loader_version: Option<&'a str>,
    pub(crate) target_game_version: Option<&'a str>,
    pub(crate) target_loader: Option<ProfileLoader>,
    pub(crate) target_loader_version: Option<&'a str>,
    pub(crate) manifest_rel_path: &'a str,
    pub(crate) manifest_sha256: &'a str,
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
}

#[derive(Clone, Debug, FromRow)]
struct MigrationRow {
    tx_id: String,
    backup_id: String,
    source_game_version: String,
    source_loader_family: String,
    source_loader_version: Option<String>,
    target_game_version: String,
    target_loader_family: String,
    target_loader_version: Option<String>,
    backup_manifest_rel_path: Option<String>,
    backup_manifest_sha256: Option<String>,
}

impl TryFrom<MigrationRow> for TransactionMigrationRecord {
    type Error = AppError;

    fn try_from(row: MigrationRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read");
        Ok(Self {
            tx_id: InstallTransactionId::parse_str(&row.tx_id).map_err(|_| storage_err())?,
            backup_id: Uuid::parse_str(&row.backup_id)
                .ok()
                .filter(|u| u.get_version() == Some(uuid::Version::Random))
                .ok_or_else(storage_err)?,
            source_game_version: row.source_game_version,
            source_loader: ProfileLoader::parse_db(&row.source_loader_family)?,
            source_loader_version: row.source_loader_version,
            target_game_version: row.target_game_version,
            target_loader: ProfileLoader::parse_db(&row.target_loader_family)?,
            target_loader_version: row.target_loader_version,
            backup_manifest_rel_path: row.backup_manifest_rel_path,
            backup_manifest_sha256: row.backup_manifest_sha256,
        })
    }
}

#[derive(Clone, Debug, FromRow)]
struct BackupRow {
    tx_id: Option<String>,
    id: String,
    profile_id: String,
    profile_revision: String,
    reason: String,
    source_game_version: String,
    source_loader_family: String,
    source_loader_version: Option<String>,
    target_game_version: Option<String>,
    target_loader_family: Option<String>,
    target_loader_version: Option<String>,
    file_count: i64,
    total_bytes: i64,
    created_at: String,
}

impl TryFrom<BackupRow> for ProfileBackupSummary {
    type Error = AppError;

    fn try_from(row: BackupRow) -> Result<Self, Self::Error> {
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, "profile_backup_read");
        let backup_id = Uuid::parse_str(&row.id).map_err(|_| storage_err())?;
        let profile_id = ProfileId::parse_str(&row.profile_id).map_err(|_| storage_err())?;
        let profile_revision = Uuid::parse_str(&row.profile_revision).map_err(|_| storage_err())?;
        let source_loader = ProfileLoader::parse_db(&row.source_loader_family)?;
        let target_loader = row
            .target_loader_family
            .as_deref()
            .map(ProfileLoader::parse_db)
            .transpose()?;
        let file_count = u64::try_from(row.file_count).map_err(|_| storage_err())?;
        let total_bytes = u64::try_from(row.total_bytes).map_err(|_| storage_err())?;
        Ok(Self {
            backup_id,
            transaction_id: row
                .tx_id
                .as_deref()
                .map(Uuid::parse_str)
                .transpose()
                .map_err(|_| storage_err())?,
            profile_id,
            profile_revision,
            reason: row.reason,
            source_game_version: row.source_game_version,
            source_loader,
            source_loader_version: row.source_loader_version,
            target_game_version: row.target_game_version,
            target_loader,
            target_loader_version: row.target_loader_version,
            file_count,
            total_bytes,
            world_compatibility_guaranteed: false,
            created_at: row.created_at,
        })
    }
}

const SELECT_TX_BY_ID: &str = "\
    SELECT id, schema_version, profile_id, job_id, source_revision, target_revision, \
    source_profile_state, plan_revision, plan_fingerprint, datapack_world, state, \
    commit_stage, lockfile_committed, sqlite_committed, lockfile_had_previous, \
    lockfile_backup_rel_path, lockfile_backup_sha256, error_code, error_message_key, \
    blocked_reason_json, created_at, updated_at, completed_at \
    FROM install_transactions WHERE id = ?";

const SELECT_OPS_BY_TX: &str = "\
    SELECT tx_id, op_index, action_kind, op_state, content_kind, target_project_json, \
    target_version_json, target_file_id_json, target_version_number, target_provenance_json, \
    installed_entry_id, installed_origin, installed_pin, explicit, source_rel_path, \
    target_rel_path, staged_rel_path, backup_rel_path, download_id, expected_size, \
    expected_sha256, expected_sha1, expected_sha512, actual_size, actual_sha256, \
    actual_sha1, actual_sha512, integrity_level, backup_size, backup_sha256 \
    FROM install_transaction_ops WHERE tx_id = ? ORDER BY op_index ASC";

pub(crate) enum JournalInspectItem {
    Valid {
        tx: Box<InstallTransactionRecord>,
        ops: Vec<InstallOpRecord>,
    },
    UnsupportedVersion {
        #[allow(dead_code)]
        tx_id_raw: String,
        profile_id: Option<ProfileId>,
        #[allow(dead_code)]
        schema_version: i64,
    },
    Corrupted {
        #[allow(dead_code)]
        tx_id_raw: String,
        profile_id: Option<ProfileId>,
        reason: RecoveryDiagnosticCode,
    },
}

const SELECT_INCOMPLETE_TXS: &str = "\
    SELECT id, schema_version, profile_id, job_id, source_revision, target_revision, \
    source_profile_state, plan_revision, plan_fingerprint, datapack_world, state, \
    commit_stage, lockfile_committed, sqlite_committed, lockfile_had_previous, \
    lockfile_backup_rel_path, lockfile_backup_sha256, error_code, error_message_key, \
    blocked_reason_json, created_at, updated_at, completed_at \
    FROM install_transactions \
    WHERE state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed') \
    ORDER BY updated_at DESC";

const SELECT_INCOMPLETE_TXS_FOR_PROFILE: &str = "\
    SELECT id, schema_version, profile_id, job_id, source_revision, target_revision, \
    source_profile_state, plan_revision, plan_fingerprint, datapack_world, state, \
    commit_stage, lockfile_committed, sqlite_committed, lockfile_had_previous, \
    lockfile_backup_rel_path, lockfile_backup_sha256, error_code, error_message_key, \
    blocked_reason_json, created_at, updated_at, completed_at \
    FROM install_transactions \
    WHERE profile_id = ? \
      AND state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed') \
    ORDER BY updated_at DESC";

#[derive(Clone)]
pub(crate) struct InstallJournalStore {
    pool: SqlitePool,
}

#[allow(dead_code)]
impl InstallJournalStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn create_transaction(
        &self,
        new_tx: &NewInstallTransaction,
    ) -> Result<InstallTransactionRecord, AppError> {
        self.create_transaction_with_migration(new_tx, None).await
    }

    pub(crate) async fn create_transaction_with_migration(
        &self,
        new_tx: &NewInstallTransaction,
        migration: Option<&NewTransactionMigration>,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_journal_create";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        sqlx::query(
            "INSERT INTO install_transactions ( \
                id, schema_version, profile_id, job_id, source_revision, target_revision, \
                source_profile_state, plan_revision, plan_fingerprint, datapack_world, \
                state, commit_stage \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'preparing', 'not_started')",
        )
        .bind(new_tx.id.as_hyphenated())
        .bind(i64::from(INSTALL_JOURNAL_SCHEMA_VERSION))
        .bind(new_tx.profile_id.as_hyphenated())
        .bind(new_tx.job_id.map(|id| id.hyphenated().to_string()))
        .bind(new_tx.source_revision.hyphenated().to_string())
        .bind(new_tx.target_revision.hyphenated().to_string())
        .bind(new_tx.source_profile_state.as_str())
        .bind(new_tx.plan_revision.hyphenated().to_string())
        .bind(&new_tx.plan_fingerprint)
        .bind(&new_tx.datapack_world)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        for op in &new_tx.ops {
            let target_project_json = op
                .target_project
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| storage_err())?;
            let target_version_json = op
                .target_version
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| storage_err())?;
            let target_file_id_json = op
                .target_file_id
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| storage_err())?;
            let target_provenance_json = op
                .target_provenance
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| storage_err())?;
            let op_index_i64 = i64::try_from(op.op_index).map_err(|_| storage_err())?;
            let expected_size = op
                .expected_size
                .map(i64::try_from)
                .transpose()
                .map_err(|_| storage_err())?;

            sqlx::query(
                "INSERT INTO install_transaction_ops ( \
                    tx_id, op_index, action_kind, op_state, content_kind, \
                    target_project_json, target_version_json, target_file_id_json, \
                    target_version_number, target_provenance_json, installed_entry_id, \
                    installed_origin, installed_pin, explicit, source_rel_path, target_rel_path, \
                    expected_size, expected_sha256, expected_sha1, expected_sha512 \
                 ) VALUES (?, ?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(new_tx.id.as_hyphenated())
            .bind(op_index_i64)
            .bind(op.action_kind.as_str())
            .bind(content_kind_str(&op.content_kind))
            .bind(target_project_json)
            .bind(target_version_json)
            .bind(target_file_id_json)
            .bind(&op.target_version_number)
            .bind(target_provenance_json)
            .bind(&op.installed_entry_id)
            .bind(op.installed_origin.map(origin_str))
            .bind(op.installed_pin.map(pin_str))
            .bind(i64::from(op.explicit))
            .bind(&op.source_rel_path)
            .bind(&op.target_rel_path)
            .bind(expected_size)
            .bind(&op.expected_sha256)
            .bind(&op.expected_sha1)
            .bind(&op.expected_sha512)
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(new_tx.id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;

        if let Some(mig) = migration {
            sqlx::query(
                "INSERT INTO install_transaction_migrations ( \
                    tx_id, backup_id, source_game_version, source_loader_family, source_loader_version, \
                    target_game_version, target_loader_family, target_loader_version \
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(new_tx.id.as_hyphenated())
            .bind(mig.backup_id.hyphenated().to_string())
            .bind(&mig.source_game_version)
            .bind(mig.source_loader.as_str())
            .bind(&mig.source_loader_version)
            .bind(&mig.target_game_version)
            .bind(mig.target_loader.as_str())
            .bind(&mig.target_loader_version)
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(row)
    }

    pub(crate) async fn get_transaction_migration(
        &self,
        tx_id: InstallTransactionId,
    ) -> Result<Option<TransactionMigrationRecord>, AppError> {
        let row: Option<MigrationRow> = sqlx::query_as(
            "SELECT tx_id, backup_id, source_game_version, source_loader_family, source_loader_version, \
             target_game_version, target_loader_family, target_loader_version, \
             backup_manifest_rel_path, backup_manifest_sha256 \
             FROM install_transaction_migrations WHERE tx_id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        row.map(TransactionMigrationRecord::try_from).transpose()
    }

    pub(crate) async fn record_migration_backup(
        &self,
        tx_id: InstallTransactionId,
        backup: &NewProfileBackup<'_>,
    ) -> Result<(), AppError> {
        const OP: &str = "record_migration_backup";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let file_count_i64 = i64::try_from(backup.file_count).map_err(|_| storage_err())?;
        let total_bytes_i64 = i64::try_from(backup.total_bytes).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let updated = sqlx::query(
            "UPDATE install_transaction_migrations \
             SET backup_manifest_rel_path = ?, backup_manifest_sha256 = ? \
             WHERE tx_id = ? AND backup_id = ?",
        )
        .bind(backup.manifest_rel_path)
        .bind(backup.manifest_sha256)
        .bind(tx_id.as_hyphenated())
        .bind(backup.id.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        if updated.rows_affected() != 1 {
            return Err(storage_err());
        }

        sqlx::query(
            "INSERT INTO profile_backups ( \
                id, profile_id, tx_id, profile_revision, reason, \
                source_game_version, source_loader_family, source_loader_version, \
                target_game_version, target_loader_family, target_loader_version, \
                manifest_rel_path, manifest_sha256, file_count, total_bytes \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(backup.id.hyphenated().to_string())
        .bind(backup.profile_id.as_hyphenated())
        .bind(backup.tx_id.map(|t| t.as_hyphenated()))
        .bind(backup.profile_revision.hyphenated().to_string())
        .bind(backup.reason)
        .bind(backup.source_game_version)
        .bind(backup.source_loader.as_str())
        .bind(backup.source_loader_version)
        .bind(backup.target_game_version)
        .bind(backup.target_loader.map(|l| l.as_str()))
        .bind(backup.target_loader_version)
        .bind(backup.manifest_rel_path)
        .bind(backup.manifest_sha256)
        .bind(file_count_i64)
        .bind(total_bytes_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn list_profile_backups(
        &self,
        profile_id: ProfileId,
    ) -> Result<Vec<ProfileBackupSummary>, AppError> {
        let rows: Vec<BackupRow> = sqlx::query_as(
            "SELECT id, tx_id, profile_id, profile_revision, reason, \
             source_game_version, source_loader_family, source_loader_version, \
             target_game_version, target_loader_family, target_loader_version, \
             file_count, total_bytes, created_at \
             FROM profile_backups WHERE profile_id = ? \
             ORDER BY created_at DESC, id DESC LIMIT 128",
        )
        .bind(profile_id.as_hyphenated())
        .fetch_all(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "list_profile_backups"))?;
        rows.into_iter()
            .map(ProfileBackupSummary::try_from)
            .collect()
    }

    pub(crate) async fn get_transaction(
        &self,
        id: InstallTransactionId,
    ) -> Result<InstallTransactionRecord, AppError> {
        let row: Option<TransactionRow> = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        let row = row.ok_or_else(|| {
            AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read")
        })?;
        InstallTransactionRecord::try_from(row)
    }

    pub(crate) async fn list_ops(
        &self,
        tx_id: InstallTransactionId,
    ) -> Result<Vec<InstallOpRecord>, AppError> {
        let rows: Vec<OpRow> = sqlx::query_as(SELECT_OPS_BY_TX)
            .bind(tx_id.as_hyphenated())
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        rows.into_iter().map(InstallOpRecord::try_from).collect()
    }

    /// Recovery contract for MH-E07-05: lists all non-terminal or `needs_repair`
    /// transactions that require startup or profile-open reconciliation.
    pub(crate) async fn list_incomplete_transactions(
        &self,
    ) -> Result<Vec<InstallTransactionRecord>, AppError> {
        let rows: Vec<TransactionRow> = sqlx::query_as(
            "SELECT id, schema_version, profile_id, job_id, source_revision, target_revision, \
             source_profile_state, plan_revision, plan_fingerprint, datapack_world, state, \
             commit_stage, lockfile_committed, sqlite_committed, lockfile_had_previous, \
             lockfile_backup_rel_path, lockfile_backup_sha256, error_code, error_message_key, \
             blocked_reason_json, created_at, updated_at, completed_at \
             FROM install_transactions \
             WHERE state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed') \
             ORDER BY updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        rows.into_iter()
            .map(InstallTransactionRecord::try_from)
            .collect()
    }

    pub(crate) async fn list_activity(&self) -> Result<Vec<InstallTransactionRecord>, AppError> {
        let rows: Vec<TransactionRow> = sqlx::query_as(
            "SELECT id, schema_version, profile_id, job_id, source_revision, target_revision,
             source_profile_state, plan_revision, plan_fingerprint, datapack_world, state,
             commit_stage, lockfile_committed, sqlite_committed, lockfile_had_previous,
             lockfile_backup_rel_path, lockfile_backup_sha256, error_code, error_message_key,
             blocked_reason_json, created_at, updated_at, completed_at FROM install_transactions
             WHERE state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed')
             OR id IN (
                 SELECT id FROM install_transactions
                 WHERE state IN ('completed', 'rolled_back', 'cancelled', 'failed')
                 ORDER BY updated_at DESC, id DESC LIMIT 64
             ) ORDER BY updated_at DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_activity_read"))?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn list_activity_downloads(
        &self,
    ) -> Result<Vec<(InstallTransactionId, DownloadId)>, AppError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT DISTINCT ops.tx_id, ops.download_id FROM install_transaction_ops ops
             JOIN install_transactions tx ON tx.id = ops.tx_id
             WHERE ops.download_id IS NOT NULL AND (
                 tx.state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed')
                 OR tx.id IN (
                     SELECT id FROM install_transactions
                     WHERE state IN ('completed', 'rolled_back', 'cancelled', 'failed')
                     ORDER BY updated_at DESC, id DESC LIMIT 64
                 )
             ) ORDER BY ops.tx_id, ops.download_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_activity_read"))?;
        rows.into_iter()
            .map(|(tx, download)| {
                Ok((
                    InstallTransactionId::parse_str(&tx)?,
                    DownloadId::parse_str(&download)?,
                ))
            })
            .collect()
    }

    pub(crate) async fn transition_transaction_state(
        &self,
        id: InstallTransactionId,
        next: InstallTransactionState,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_journal_transition";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current.state.can_transition_to(next) {
            return Err(AppError::new(ErrorCode::InstallStorageFailed, OP));
        }

        if next.is_terminal() {
            sqlx::query(
                "UPDATE install_transactions \
                 SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                     completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ?",
            )
            .bind(next.as_str())
            .bind(id.as_hyphenated())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        } else {
            sqlx::query(
                "UPDATE install_transactions \
                 SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ?",
            )
            .bind(next.as_str())
            .bind(id.as_hyphenated())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    pub(crate) async fn mark_profile_installing(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        expected_revision: Uuid,
        expected_state: ProfileState,
    ) -> Result<(), AppError> {
        const OP: &str = "install_mark_profile_installing";
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;

        if !expected_state.can_transition_to(ProfileState::Installing) {
            return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
        }
        let res = sqlx::query(
            "UPDATE profiles \
             SET state = 'installing', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND state = ? AND revision = ?",
        )
        .bind(profile_id.as_hyphenated())
        .bind(expected_state.as_str())
        .bind(expected_revision.hyphenated().to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, OP))?;

        if res.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        let current: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        let current = InstallTransactionRecord::try_from(current)?;
        if !current
            .state
            .can_transition_to(InstallTransactionState::BackingUp)
        {
            return Err(AppError::new(ErrorCode::InstallStorageFailed, OP));
        }

        sqlx::query(
            "UPDATE install_transactions \
             SET state = 'backing_up', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;

        tx.commit()
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        Ok(())
    }

    pub(crate) async fn record_op_artifact_ready(
        &self,
        tx_id: InstallTransactionId,
        op_index: usize,
        artifact: OpArtifactReady<'_>,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_op_artifact";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let op_index_i64 = i64::try_from(op_index).map_err(|_| storage_err())?;
        let actual_size_i64 = i64::try_from(artifact.actual_size).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let state_str: String = sqlx::query_scalar(
            "SELECT op_state FROM install_transaction_ops WHERE tx_id = ? AND op_index = ?",
        )
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let current = InstallOpState::parse_db(&state_str)?;
        if !current.can_transition_to(InstallOpState::ArtifactReady) {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transaction_ops \
             SET op_state = 'artifact_ready', download_id = ?, actual_size = ?, \
                 actual_sha256 = ?, actual_sha1 = ?, actual_sha512 = ?, integrity_level = ? \
             WHERE tx_id = ? AND op_index = ?",
        )
        .bind(artifact.download_id.map(|d| d.as_hyphenated()))
        .bind(actual_size_i64)
        .bind(artifact.actual_sha256)
        .bind(artifact.actual_sha1)
        .bind(artifact.actual_sha512)
        .bind(artifact.integrity_level.as_str())
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn record_op_backed_up(
        &self,
        tx_id: InstallTransactionId,
        op_index: usize,
        backup_rel_path: &str,
        backup_size: u64,
        backup_sha256: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_op_backup";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let op_index_i64 = i64::try_from(op_index).map_err(|_| storage_err())?;
        let backup_size_i64 = i64::try_from(backup_size).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let state_str: String = sqlx::query_scalar(
            "SELECT op_state FROM install_transaction_ops WHERE tx_id = ? AND op_index = ?",
        )
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let current = InstallOpState::parse_db(&state_str)?;
        if !current.can_transition_to(InstallOpState::BackedUp) {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transaction_ops \
             SET op_state = 'backed_up', backup_rel_path = ?, backup_size = ?, backup_sha256 = ? \
             WHERE tx_id = ? AND op_index = ?",
        )
        .bind(backup_rel_path)
        .bind(backup_size_i64)
        .bind(backup_sha256)
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn record_op_staged(
        &self,
        tx_id: InstallTransactionId,
        op_index: usize,
        staged_rel_path: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_op_stage";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let op_index_i64 = i64::try_from(op_index).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let state_str: String = sqlx::query_scalar(
            "SELECT op_state FROM install_transaction_ops WHERE tx_id = ? AND op_index = ?",
        )
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let current = InstallOpState::parse_db(&state_str)?;
        if !current.can_transition_to(InstallOpState::Staged) {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transaction_ops SET op_state = 'staged', staged_rel_path = ? \
             WHERE tx_id = ? AND op_index = ?",
        )
        .bind(staged_rel_path)
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn record_op_state(
        &self,
        tx_id: InstallTransactionId,
        op_index: usize,
        next: InstallOpState,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_op_state";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let op_index_i64 = i64::try_from(op_index).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let state_str: String = sqlx::query_scalar(
            "SELECT op_state FROM install_transaction_ops WHERE tx_id = ? AND op_index = ?",
        )
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let current = InstallOpState::parse_db(&state_str)?;
        if !current.can_transition_to(next) {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transaction_ops SET op_state = ? WHERE tx_id = ? AND op_index = ?",
        )
        .bind(next.as_str())
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn record_lockfile_backup(
        &self,
        tx_id: InstallTransactionId,
        had_previous: bool,
        backup_rel_path: Option<&str>,
        backup_sha256: Option<&str>,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_lockfile_backup";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        sqlx::query(
            "UPDATE install_transactions \
             SET lockfile_had_previous = ?, lockfile_backup_rel_path = ?, \
                 lockfile_backup_sha256 = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(i64::from(had_previous))
        .bind(backup_rel_path)
        .bind(backup_sha256)
        .bind(tx_id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn record_commit_stage(
        &self,
        tx_id: InstallTransactionId,
        next_stage: CommitStage,
    ) -> Result<(), AppError> {
        const OP: &str = "install_journal_commit_stage";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current.commit_stage.can_transition_to(next_stage) {
            return Err(storage_err());
        }
        let lockfile_committed = i64::from(
            current.lockfile_committed
                || matches!(
                    next_stage,
                    CommitStage::LockfileCommitted
                        | CommitStage::SqliteCommitted
                        | CommitStage::Finalized
                ),
        );
        let sqlite_committed = i64::from(
            current.sqlite_committed
                || matches!(
                    next_stage,
                    CommitStage::SqliteCommitted | CommitStage::Finalized
                ),
        );
        sqlx::query(
            "UPDATE install_transactions \
             SET commit_stage = ?, lockfile_committed = ?, sqlite_committed = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(next_stage.as_str())
        .bind(lockfile_committed)
        .bind(sqlite_committed)
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    /// Atomically commits `profiles` (`state = 'ready'`, `revision = target_revision`)
    /// and marks the journal `sqlite_committed`.
    pub(crate) async fn commit_profile_and_journal(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        source_revision: Uuid,
        target_revision: Uuid,
    ) -> Result<(), AppError> {
        const OP: &str = "install_commit_sqlite";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if current.state != InstallTransactionState::Committing
            || current.commit_stage != CommitStage::LockfileCommitted
        {
            return Err(storage_err());
        }

        let mig_row: Option<MigrationRow> = sqlx::query_as(
            "SELECT tx_id, backup_id, source_game_version, source_loader_family, source_loader_version, \
             target_game_version, target_loader_family, target_loader_version, \
             backup_manifest_rel_path, backup_manifest_sha256 \
             FROM install_transaction_migrations WHERE tx_id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let migration = mig_row
            .map(TransactionMigrationRecord::try_from)
            .transpose()?;

        let profile_res = if let Some(ref mig) = migration {
            sqlx::query(
                "UPDATE profiles \
                 SET state = 'ready', revision = ?, \
                     game_version = ?, loader_family = ?, loader_version = ?, \
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ? AND state = 'installing' AND revision = ? \
                   AND game_version = ? AND loader_family = ? AND loader_version IS ?",
            )
            .bind(target_revision.hyphenated().to_string())
            .bind(&mig.target_game_version)
            .bind(mig.target_loader.as_str())
            .bind(&mig.target_loader_version)
            .bind(profile_id.as_hyphenated())
            .bind(source_revision.hyphenated().to_string())
            .bind(&mig.source_game_version)
            .bind(mig.source_loader.as_str())
            .bind(&mig.source_loader_version)
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?
        } else {
            sqlx::query(
                "UPDATE profiles \
                 SET state = 'ready', revision = ?, \
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ? AND state = 'installing' AND revision = ?",
            )
            .bind(target_revision.hyphenated().to_string())
            .bind(profile_id.as_hyphenated())
            .bind(source_revision.hyphenated().to_string())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?
        };

        if profile_res.rows_affected() != 1 {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        sqlx::query(
            "UPDATE install_transactions \
             SET commit_stage = 'sqlite_committed', sqlite_committed = 1, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn finalize_completed(
        &self,
        tx_id: InstallTransactionId,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_finalize";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current
            .state
            .can_transition_to(InstallTransactionState::Completed)
            || !current
                .commit_stage
                .can_transition_to(CommitStage::Finalized)
        {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transactions \
             SET state = 'completed', commit_stage = 'finalized', \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                 completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    pub(crate) async fn finalize_rollback_and_restore_profile(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        source_revision: Uuid,
        source_state: ProfileState,
        terminal_tx_state: InstallTransactionState,
        error: Option<(ErrorCode, Option<&InstallBlockedReason>)>,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_rollback_finalize";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        if !matches!(
            terminal_tx_state,
            InstallTransactionState::RolledBack
                | InstallTransactionState::Cancelled
                | InstallTransactionState::Failed
        ) {
            return Err(storage_err());
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current.state.can_transition_to(terminal_tx_state) {
            return Err(storage_err());
        }

        // Restore profile from `installing` back to its pre-transaction state if it was marked `installing`.
        let profile_state_now: Option<String> =
            sqlx::query_scalar("SELECT state FROM profiles WHERE id = ?")
                .bind(profile_id.as_hyphenated())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| storage_err())?;
        if profile_state_now.as_deref() == Some("installing") {
            sqlx::query(
                "UPDATE profiles \
                 SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ? AND state = 'installing' AND revision = ?",
            )
            .bind(source_state.as_str())
            .bind(profile_id.as_hyphenated())
            .bind(source_revision.hyphenated().to_string())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        let blocked_json = error
            .as_ref()
            .and_then(|(_, b)| b.as_ref())
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| storage_err())?;
        sqlx::query(
            "UPDATE install_transactions \
             SET state = ?, error_code = ?, error_message_key = ?, blocked_reason_json = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                 completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(terminal_tx_state.as_str())
        .bind(error.as_ref().map(|(c, _)| c.label()))
        .bind(error.as_ref().map(|(c, _)| c.message_key()))
        .bind(blocked_json)
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    pub(crate) async fn mark_needs_repair(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        error_code: ErrorCode,
        blocked_reason: Option<&InstallBlockedReason>,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_mark_needs_repair";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        sqlx::query(
            "UPDATE profiles \
             SET state = 'needs_repair', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(profile_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        let blocked_json = blocked_reason
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| storage_err())?;
        sqlx::query(
            "UPDATE install_transactions \
             SET state = 'needs_repair', error_code = ?, error_message_key = ?, \
                 blocked_reason_json = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                 completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(error_code.label())
        .bind(error_code.message_key())
        .bind(blocked_json)
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    /// Inspects incomplete (non-terminal or `needs_repair`) journal rows gracefully,
    /// isolating unsupported schema versions and corrupted rows without failing
    /// recovery for other profiles or destroying user/backup data.
    pub(crate) async fn inspect_incomplete_transactions(
        &self,
    ) -> Result<Vec<JournalInspectItem>, AppError> {
        let rows: Vec<TransactionRow> = sqlx::query_as(SELECT_INCOMPLETE_TXS)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        self.inspect_rows(rows).await
    }

    pub(crate) async fn inspect_incomplete_for_profile(
        &self,
        profile_id: ProfileId,
    ) -> Result<Vec<JournalInspectItem>, AppError> {
        let rows: Vec<TransactionRow> = sqlx::query_as(SELECT_INCOMPLETE_TXS_FOR_PROFILE)
            .bind(profile_id.as_hyphenated())
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        self.inspect_rows(rows).await
    }

    async fn inspect_rows(
        &self,
        rows: Vec<TransactionRow>,
    ) -> Result<Vec<JournalInspectItem>, AppError> {
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let tx_id_raw = row.id.clone();
            let profile_id = ProfileId::parse_str(&row.profile_id).ok();
            if row.schema_version != i64::from(INSTALL_JOURNAL_SCHEMA_VERSION) {
                items.push(JournalInspectItem::UnsupportedVersion {
                    tx_id_raw,
                    profile_id,
                    schema_version: row.schema_version,
                });
                continue;
            }
            let tx = match InstallTransactionRecord::try_from(row) {
                Ok(tx) => tx,
                Err(_) => {
                    items.push(JournalInspectItem::Corrupted {
                        tx_id_raw,
                        profile_id,
                        reason: RecoveryDiagnosticCode::JournalCorrupted,
                    });
                    continue;
                }
            };
            let ops = match self.list_ops(tx.id).await {
                Ok(ops) if validate_journal_ops(&ops) => ops,
                _ => {
                    items.push(JournalInspectItem::Corrupted {
                        tx_id_raw,
                        profile_id: Some(tx.profile_id),
                        reason: RecoveryDiagnosticCode::JournalCorrupted,
                    });
                    continue;
                }
            };
            items.push(JournalInspectItem::Valid {
                tx: Box::new(tx),
                ops,
            });
        }
        Ok(items)
    }

    pub(crate) async fn get_tx_terminal_status(
        &self,
        tx_id: InstallTransactionId,
    ) -> Result<Option<InstallTransactionState>, AppError> {
        let row: Option<TransactionRow> = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, "install_journal_read"))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let record = InstallTransactionRecord::try_from(row)?;
        Ok(Some(record.state))
    }

    pub(crate) async fn list_profiles_in_state(
        &self,
        state: ProfileState,
    ) -> Result<Vec<ProfileId>, AppError> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM profiles WHERE state = ?")
            .bind(state.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|_| AppError::new(ErrorCode::ProfileStorageFailed, "list_profiles_state"))?;
        let mut out = Vec::new();
        for raw in ids {
            if let Ok(pid) = ProfileId::parse_str(&raw) {
                out.push(pid);
            }
        }
        Ok(out)
    }

    pub(crate) async fn begin_recovery_for_transaction(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        next_tx_state: InstallTransactionState,
        mark_profile_installing: bool,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_recovery_begin";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current.state.can_transition_to(next_tx_state) {
            return Err(storage_err());
        }

        if mark_profile_installing {
            let p_state: Option<String> =
                sqlx::query_scalar("SELECT state FROM profiles WHERE id = ?")
                    .bind(profile_id.as_hyphenated())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|_| storage_err())?;
            match p_state.as_deref() {
                Some("running") | Some("deleting") => {
                    return Err(AppError::new(ErrorCode::ProfileLocked, OP));
                }
                Some("installing") => {}
                Some(other)
                    if other == current.source_profile_state.as_str()
                        || other == ProfileState::NeedsRepair.as_str() =>
                {
                    let res = sqlx::query(
                        "UPDATE profiles \
                         SET state = 'installing', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                         WHERE id = ? AND revision = ?",
                    )
                    .bind(profile_id.as_hyphenated())
                    .bind(current.source_revision.hyphenated().to_string())
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| storage_err())?;
                    if res.rows_affected() != 1 {
                        return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
                    }
                }
                _ => {}
            }
        }

        sqlx::query(
            "UPDATE install_transactions \
             SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(next_tx_state.as_str())
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    pub(crate) async fn record_op_state_recovery(
        &self,
        tx_id: InstallTransactionId,
        op_index: usize,
        next: InstallOpState,
    ) -> Result<(), AppError> {
        const OP: &str = "install_recovery_op_state";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let op_index_i64 = i64::try_from(op_index).map_err(|_| storage_err())?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;
        let state_str: String = sqlx::query_scalar(
            "SELECT op_state FROM install_transaction_ops WHERE tx_id = ? AND op_index = ?",
        )
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let current = InstallOpState::parse_db(&state_str)?;
        if current == next {
            tx.commit().await.map_err(|_| storage_err())?;
            return Ok(());
        }
        if !current.can_transition_to(next) {
            return Err(storage_err());
        }
        sqlx::query(
            "UPDATE install_transaction_ops SET op_state = ? WHERE tx_id = ? AND op_index = ?",
        )
        .bind(next.as_str())
        .bind(tx_id.as_hyphenated())
        .bind(op_index_i64)
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn commit_profile_and_journal_from_recovery(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        source_revision: Uuid,
        target_revision: Uuid,
    ) -> Result<(), AppError> {
        const OP: &str = "install_recovery_commit_sqlite";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if current.state != InstallTransactionState::Committing {
            return Err(storage_err());
        }

        let profile_meta: Option<(String, String)> =
            sqlx::query_as("SELECT state, revision FROM profiles WHERE id = ?")
                .bind(profile_id.as_hyphenated())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| storage_err())?;
        let (p_state, p_rev) =
            profile_meta.ok_or_else(|| AppError::new(ErrorCode::ProfileNotFound, OP))?;
        let source_rev_str = source_revision.hyphenated().to_string();
        let target_rev_str = target_revision.hyphenated().to_string();

        let mig_row: Option<MigrationRow> = sqlx::query_as(
            "SELECT tx_id, backup_id, source_game_version, source_loader_family, source_loader_version, \
             target_game_version, target_loader_family, target_loader_version, \
             backup_manifest_rel_path, backup_manifest_sha256 \
             FROM install_transaction_migrations WHERE tx_id = ?",
        )
        .bind(tx_id.as_hyphenated())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| storage_err())?;
        let migration = mig_row
            .map(TransactionMigrationRecord::try_from)
            .transpose()?;

        if p_rev == target_rev_str {
            if !matches!(p_state.as_str(), "installing" | "needs_repair" | "ready") {
                return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
            }
            if p_state != "ready" {
                let res = sqlx::query(
                    "UPDATE profiles \
                     SET state = 'ready', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                     WHERE id = ? AND revision = ? AND state IN ('installing', 'needs_repair')",
                )
                .bind(profile_id.as_hyphenated())
                .bind(&target_rev_str)
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_err())?;
                if res.rows_affected() != 1 {
                    return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
                }
            }
        } else if p_rev == source_rev_str
            && matches!(p_state.as_str(), "installing" | "needs_repair")
        {
            let profile_res = if let Some(ref mig) = migration {
                sqlx::query(
                    "UPDATE profiles \
                     SET state = 'ready', revision = ?, \
                         game_version = ?, loader_family = ?, loader_version = ?, \
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                     WHERE id = ? AND revision = ? \
                       AND game_version = ? AND loader_family = ? AND loader_version IS ?",
                )
                .bind(&target_rev_str)
                .bind(&mig.target_game_version)
                .bind(mig.target_loader.as_str())
                .bind(&mig.target_loader_version)
                .bind(profile_id.as_hyphenated())
                .bind(&source_rev_str)
                .bind(&mig.source_game_version)
                .bind(mig.source_loader.as_str())
                .bind(&mig.source_loader_version)
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_err())?
            } else {
                sqlx::query(
                    "UPDATE profiles \
                     SET state = 'ready', revision = ?, \
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                     WHERE id = ? AND revision = ?",
                )
                .bind(&target_rev_str)
                .bind(profile_id.as_hyphenated())
                .bind(&source_rev_str)
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_err())?
            };
            if profile_res.rows_affected() != 1 {
                return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
            }
        } else {
            return Err(AppError::new(ErrorCode::ProfileRevisionMismatch, OP));
        }

        if current.commit_stage != CommitStage::SqliteCommitted
            && current.commit_stage != CommitStage::Finalized
        {
            sqlx::query(
                "UPDATE install_transactions \
                 SET commit_stage = 'sqlite_committed', lockfile_committed = 1, sqlite_committed = 1, \
                     error_code = NULL, error_message_key = NULL, blocked_reason_json = NULL, \
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ?",
            )
            .bind(tx_id.as_hyphenated())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        tx.commit().await.map_err(|_| storage_err())?;
        Ok(())
    }

    pub(crate) async fn finalize_rollback_recovery(
        &self,
        tx_id: InstallTransactionId,
        profile_id: ProfileId,
        source_revision: Uuid,
        source_state: ProfileState,
        error: Option<(ErrorCode, Option<&InstallBlockedReason>)>,
    ) -> Result<InstallTransactionRecord, AppError> {
        const OP: &str = "install_recovery_rollback_finalize";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| storage_err())?;

        let row: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        let current = InstallTransactionRecord::try_from(row)?;
        if !current
            .state
            .can_transition_to(InstallTransactionState::RolledBack)
        {
            return Err(storage_err());
        }

        let profile_state_now: Option<String> =
            sqlx::query_scalar("SELECT state FROM profiles WHERE id = ?")
                .bind(profile_id.as_hyphenated())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| storage_err())?;
        if matches!(
            profile_state_now.as_deref(),
            Some("installing") | Some("needs_repair")
        ) {
            sqlx::query(
                "UPDATE profiles \
                 SET state = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ? AND state IN ('installing', 'needs_repair') AND revision = ?",
            )
            .bind(source_state.as_str())
            .bind(profile_id.as_hyphenated())
            .bind(source_revision.hyphenated().to_string())
            .execute(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        }

        let blocked_json = error
            .as_ref()
            .and_then(|(_, b)| b.as_ref())
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| storage_err())?;
        sqlx::query(
            "UPDATE install_transactions \
             SET state = 'rolled_back', commit_stage = 'not_started', \
                 lockfile_committed = 0, sqlite_committed = 0, \
                 error_code = ?, error_message_key = ?, blocked_reason_json = ?, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                 completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(error.as_ref().map(|(c, _)| c.label()))
        .bind(error.as_ref().map(|(c, _)| c.message_key()))
        .bind(blocked_json)
        .bind(tx_id.as_hyphenated())
        .execute(&mut *tx)
        .await
        .map_err(|_| storage_err())?;

        let updated: TransactionRow = sqlx::query_as(SELECT_TX_BY_ID)
            .bind(tx_id.as_hyphenated())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| storage_err())?;
        tx.commit().await.map_err(|_| storage_err())?;
        InstallTransactionRecord::try_from(updated)
    }

    pub(crate) async fn mark_profile_needs_repair_only(
        &self,
        profile_id: ProfileId,
    ) -> Result<(), AppError> {
        const OP: &str = "install_mark_profile_needs_repair";
        let storage_err = || AppError::new(ErrorCode::InstallStorageFailed, OP);
        sqlx::query(
            "UPDATE profiles \
             SET state = 'needs_repair', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND state NOT IN ('running', 'deleting', 'archived')",
        )
        .bind(profile_id.as_hyphenated())
        .execute(&self.pool)
        .await
        .map_err(|_| storage_err())?;
        Ok(())
    }
}

fn validate_journal_ops(ops: &[InstallOpRecord]) -> bool {
    if ops.is_empty() {
        return false;
    }
    for (idx, op) in ops.iter().enumerate() {
        if op.op_index != idx {
            return false;
        }
        if op.action_kind.needs_artifact() && op.target_rel_path.is_none() {
            return false;
        }
        if op.action_kind.needs_backup() && op.source_rel_path.is_none() {
            return false;
        }
    }
    true
}

impl InstallOpRecord {
    pub(crate) fn is_disable_toggle(&self) -> bool {
        self.action_kind == InstallOpAction::Replace
            && self
                .source_rel_path
                .as_deref()
                .zip(self.target_rel_path.as_deref())
                .is_some_and(|(source, target)| {
                    target.strip_suffix(modhub::lockfile::DISABLED_SUFFIX) == Some(source)
                })
    }

    pub(crate) fn is_local_content(&self) -> bool {
        if self.action_kind == InstallOpAction::Install && self.target_project.is_none() {
            return true;
        }
        if self.action_kind != InstallOpAction::Replace {
            return false;
        }
        let (Some(source), Some(target)) = (&self.source_rel_path, &self.target_rel_path) else {
            return false;
        };
        source.strip_suffix(modhub::lockfile::DISABLED_SUFFIX) == Some(target.as_str())
            || target.strip_suffix(modhub::lockfile::DISABLED_SUFFIX) == Some(source.as_str())
    }
}

#[allow(dead_code)]
fn content_kind_str(kind: &ContentKind) -> &str {
    match kind {
        ContentKind::Mod => "mod",
        ContentKind::ResourcePack => "resource_pack",
        ContentKind::ShaderPack => "shader_pack",
        ContentKind::DataPack => "data_pack",
        ContentKind::World => "world",
        ContentKind::Modpack => "modpack",
        ContentKind::Other(other) => other.as_str(),
    }
}

#[allow(dead_code)]
fn parse_content_kind(raw: &str) -> ContentKind {
    match raw {
        "mod" => ContentKind::Mod,
        "resource_pack" => ContentKind::ResourcePack,
        "shader_pack" => ContentKind::ShaderPack,
        "data_pack" => ContentKind::DataPack,
        "world" => ContentKind::World,
        "modpack" => ContentKind::Modpack,
        other => ContentKind::Other(other.to_owned()),
    }
}

fn origin_str(origin: InstalledOrigin) -> &'static str {
    match origin {
        InstalledOrigin::Managed => "managed",
        InstalledOrigin::Manual => "manual",
        InstalledOrigin::Unknown => "unknown",
    }
}

fn pin_str(pin: PinMode) -> &'static str {
    match pin {
        PinMode::None => "none",
        PinMode::Version => "version",
        PinMode::File => "file",
    }
}

#[allow(dead_code)]
fn parse_error_code(label: &str) -> Option<ErrorCode> {
    match label {
        "INVALID_REQUEST" => Some(ErrorCode::InvalidRequest),
        "PATH_INVALID" => Some(ErrorCode::PathInvalid),
        "STORAGE_UNAVAILABLE" => Some(ErrorCode::StorageUnavailable),
        "PROFILE_NOT_FOUND" => Some(ErrorCode::ProfileNotFound),
        "PROFILE_LOCKED" => Some(ErrorCode::ProfileLocked),
        "PROFILE_REVISION_MISMATCH" => Some(ErrorCode::ProfileRevisionMismatch),
        "PROFILE_INVALID_STATE" => Some(ErrorCode::ProfileInvalidState),
        "PROFILE_STORAGE_FAILED" => Some(ErrorCode::ProfileStorageFailed),
        "FILE_RESTRICTED" => Some(ErrorCode::FileRestricted),
        "HASH_MISMATCH" => Some(ErrorCode::HashMismatch),
        "DISK_FULL" => Some(ErrorCode::DiskFull),
        "UNSAFE_ARCHIVE" => Some(ErrorCode::UnsafeArchive),
        "LOCAL_LIMIT_EXCEEDED" => Some(ErrorCode::LocalLimitExceeded),
        "LOCAL_READ_FAILED" => Some(ErrorCode::LocalReadFailed),
        "PROVIDER_CANCELLED" => Some(ErrorCode::ProviderCancelled),
        "PLAN_STALE" => Some(ErrorCode::PlanStale),
        "INSTALL_CONFLICT" => Some(ErrorCode::InstallConflict),
        "INSTALL_STORAGE_FAILED" => Some(ErrorCode::InstallStorageFailed),
        "PROFILE_NEEDS_REPAIR" => Some(ErrorCode::ProfileNeedsRepair),
        "JOB_INTERRUPTED" => Some(ErrorCode::JobInterrupted),
        "DOWNLOAD_NOT_FOUND" => Some(ErrorCode::DownloadNotFound),
        "DOWNLOAD_CAPACITY" => Some(ErrorCode::DownloadCapacity),
        "DOWNLOAD_INVALID_STATE" => Some(ErrorCode::DownloadInvalidState),
        "DOWNLOAD_STORAGE_FAILED" => Some(ErrorCode::DownloadStorageFailed),
        _ => None,
    }
}
