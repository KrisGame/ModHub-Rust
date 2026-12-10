//! Pure domain model, state machine, journal invariants, target path rules,
//! archive path safety rules, disk budget calculation, and Adaptive Spatial UI
//! progress DTOs for the transactional installation engine (§11.3, INST-02–05,
//! DEP-07, DEP-09).
//!
//! No Tauri, SQLx, or filesystem dependencies live in this module.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    downloads::IntegrityLevel,
    error::{AppError, ErrorCode},
    jobs::JobId,
    lockfile::{is_disabled_filename, is_safe_path_component},
    profiles::{ProfileId, ProfileState},
    providers::ContentKind,
};

pub const INSTALL_JOURNAL_SCHEMA_VERSION: u32 = 1;
pub const INSTALL_CHANGED_EVENT: &str = "install:changed";
pub const RECOVERY_CHANGED_EVENT: &str = "install:recovery_changed";

pub const MAX_INSTALL_OPS: usize = 2_048;
pub const MAX_INSTALL_FILENAME_LEN: usize = 256;
pub const MAX_INSTALL_REL_PATH_LEN: usize = 512;
pub const MAX_ARCHIVE_PATH_LEN: usize = 1_024;
pub const MAX_ARCHIVE_DEPTH: usize = 32;
pub const MAX_ARCHIVE_ENTRIES: usize = 8_192;
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ARCHIVE_RATIO_CHECK_THRESHOLD: u64 = 1024 * 1024;
pub const MAX_ARCHIVE_COMPRESSION_RATIO: u64 = 100;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct InstallTransactionId(Uuid);

impl InstallTransactionId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(uuid: Uuid) -> Result<Self, AppError> {
        if uuid.get_version() != Some(uuid::Version::Random) {
            return Err(AppError::invalid_request("install_transaction_id"));
        }
        Ok(Self(uuid))
    }

    pub fn parse_str(value: &str) -> Result<Self, AppError> {
        let uuid = Uuid::parse_str(value)
            .map_err(|_| AppError::invalid_request("install_transaction_id"))?;
        Self::from_uuid(uuid)
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }

    pub fn as_hyphenated(self) -> String {
        self.0.hyphenated().to_string()
    }
}

/// Durable execution state of a transactional installation (§11.1, §11.3).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallTransactionState {
    Preparing,
    Downloading,
    Verifying,
    BackingUp,
    Applying,
    Committing,
    Completed,
    RollingBack,
    RolledBack,
    Cancelled,
    Failed,
    NeedsRepair,
}

impl InstallTransactionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::BackingUp => "backing_up",
            Self::Applying => "applying",
            Self::Committing => "committing",
            Self::Completed => "completed",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::NeedsRepair => "needs_repair",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "preparing" => Ok(Self::Preparing),
            "downloading" => Ok(Self::Downloading),
            "verifying" => Ok(Self::Verifying),
            "backing_up" => Ok(Self::BackingUp),
            "applying" => Ok(Self::Applying),
            "committing" => Ok(Self::Committing),
            "completed" => Ok(Self::Completed),
            "rolling_back" => Ok(Self::RollingBack),
            "rolled_back" => Ok(Self::RolledBack),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            "needs_repair" => Ok(Self::NeedsRepair),
            _ => Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "install_journal_read",
            )),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::RolledBack | Self::Cancelled | Self::Failed | Self::NeedsRepair
        )
    }

    pub fn is_cancellable(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::Downloading
                | Self::Verifying
                | Self::BackingUp
                | Self::Applying
        )
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        match self {
            Self::Preparing => matches!(
                next,
                Self::Downloading
                    | Self::Verifying
                    | Self::BackingUp
                    | Self::RollingBack
                    | Self::Cancelled
                    | Self::Failed
                    | Self::NeedsRepair
            ),
            Self::Downloading => matches!(
                next,
                Self::Verifying
                    | Self::RollingBack
                    | Self::Cancelled
                    | Self::Failed
                    | Self::NeedsRepair
            ),
            Self::Verifying => matches!(
                next,
                Self::BackingUp
                    | Self::Applying
                    | Self::RollingBack
                    | Self::Cancelled
                    | Self::Failed
                    | Self::NeedsRepair
            ),
            Self::BackingUp => matches!(
                next,
                Self::Applying
                    | Self::RollingBack
                    | Self::Cancelled
                    | Self::Failed
                    | Self::NeedsRepair
            ),
            Self::Applying => matches!(
                next,
                Self::Committing | Self::RollingBack | Self::NeedsRepair
            ),
            Self::Committing => matches!(
                next,
                Self::Completed | Self::RollingBack | Self::Failed | Self::NeedsRepair
            ),
            Self::RollingBack => matches!(
                next,
                Self::RolledBack | Self::Cancelled | Self::Failed | Self::NeedsRepair
            ),
            Self::NeedsRepair => matches!(next, Self::Committing | Self::RollingBack),
            Self::Completed | Self::RolledBack | Self::Cancelled | Self::Failed => false,
        }
    }

    pub fn phase(self) -> InstallPhase {
        match self {
            Self::Preparing => InstallPhase::Preparing,
            Self::Downloading => InstallPhase::Downloading,
            Self::Verifying => InstallPhase::Verifying,
            Self::BackingUp => InstallPhase::BackingUp,
            Self::Applying => InstallPhase::Installing,
            Self::Committing => InstallPhase::Committing,
            Self::Completed => InstallPhase::Completed,
            Self::RollingBack | Self::RolledBack => InstallPhase::RollingBack,
            Self::Cancelled => InstallPhase::Cancelled,
            Self::Failed => InstallPhase::Failed,
            Self::NeedsRepair => InstallPhase::NeedsRepair,
        }
    }
}

/// Explicit sub-stage of the coordinated FS + lockfile + SQLite commit boundary
/// recorded before/after irreversible commit steps for MH-E07-05 recovery.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitStage {
    NotStarted,
    FsApplied,
    LockfileCommitted,
    SqliteCommitted,
    Finalized,
}

impl CommitStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::FsApplied => "fs_applied",
            Self::LockfileCommitted => "lockfile_committed",
            Self::SqliteCommitted => "sqlite_committed",
            Self::Finalized => "finalized",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "not_started" => Ok(Self::NotStarted),
            "fs_applied" => Ok(Self::FsApplied),
            "lockfile_committed" => Ok(Self::LockfileCommitted),
            "sqlite_committed" => Ok(Self::SqliteCommitted),
            "finalized" => Ok(Self::Finalized),
            _ => Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "install_journal_read",
            )),
        }
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        matches!(
            (self, next),
            (Self::NotStarted, Self::FsApplied)
                | (Self::FsApplied, Self::LockfileCommitted | Self::NotStarted)
                | (
                    Self::LockfileCommitted,
                    Self::SqliteCommitted | Self::NotStarted
                )
                | (Self::SqliteCommitted, Self::Finalized)
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOpAction {
    Install,
    Keep,
    Upgrade,
    Downgrade,
    Replace,
    Remove,
}

impl InstallOpAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Keep => "keep",
            Self::Upgrade => "upgrade",
            Self::Downgrade => "downgrade",
            Self::Replace => "replace",
            Self::Remove => "remove",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "install" => Ok(Self::Install),
            "keep" => Ok(Self::Keep),
            "upgrade" => Ok(Self::Upgrade),
            "downgrade" => Ok(Self::Downgrade),
            "replace" => Ok(Self::Replace),
            "remove" => Ok(Self::Remove),
            _ => Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "install_journal_read",
            )),
        }
    }

    pub fn needs_artifact(self) -> bool {
        matches!(
            self,
            Self::Install | Self::Upgrade | Self::Downgrade | Self::Replace
        )
    }

    pub fn needs_backup(self) -> bool {
        matches!(
            self,
            Self::Upgrade | Self::Downgrade | Self::Replace | Self::Remove
        )
    }

    pub fn mutates_disk(self) -> bool {
        self != Self::Keep
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOpState {
    Pending,
    ArtifactReady,
    BackedUp,
    Staged,
    Applied,
    RolledBack,
    Failed,
}

impl InstallOpState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::ArtifactReady => "artifact_ready",
            Self::BackedUp => "backed_up",
            Self::Staged => "staged",
            Self::Applied => "applied",
            Self::RolledBack => "rolled_back",
            Self::Failed => "failed",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "pending" => Ok(Self::Pending),
            "artifact_ready" => Ok(Self::ArtifactReady),
            "backed_up" => Ok(Self::BackedUp),
            "staged" => Ok(Self::Staged),
            "applied" => Ok(Self::Applied),
            "rolled_back" => Ok(Self::RolledBack),
            "failed" => Ok(Self::Failed),
            _ => Err(AppError::new(
                ErrorCode::InstallStorageFailed,
                "install_journal_read",
            )),
        }
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        match self {
            Self::Pending => matches!(
                next,
                Self::ArtifactReady
                    | Self::BackedUp
                    | Self::Staged
                    | Self::Applied
                    | Self::RolledBack
                    | Self::Failed
            ),
            Self::ArtifactReady => matches!(
                next,
                Self::BackedUp | Self::Staged | Self::Failed | Self::RolledBack
            ),
            Self::BackedUp => matches!(
                next,
                Self::Staged | Self::Applied | Self::RolledBack | Self::Failed
            ),
            Self::Staged => matches!(
                next,
                Self::BackedUp | Self::Applied | Self::RolledBack | Self::Failed
            ),
            Self::Applied => matches!(next, Self::RolledBack | Self::Failed),
            Self::RolledBack | Self::Failed => false,
        }
    }
}

/// UI-facing phase aligned with Adaptive Spatial UI activity surfaces.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    Preparing,
    Downloading,
    Verifying,
    BackingUp,
    Installing,
    Committing,
    CheckingRecovery,
    Recovering,
    RollingBack,
    FinalizingCommit,
    Recovered,
    Completed,
    Cancelled,
    Failed,
    NeedsRepair,
}

/// Progress DTO that explicitly keeps `percent` and `total_bytes` as `None`
/// whenever the total operation volume is unknown (no fake 0%/100%).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallProgress {
    pub phase: InstallPhase,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub bytes_processed: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub indeterminate: bool,
    pub current_item: Option<String>,
}

impl InstallProgress {
    pub fn determinate_bytes(
        phase: InstallPhase,
        completed_steps: usize,
        total_steps: usize,
        bytes_processed: u64,
        total_bytes: u64,
        current_item: Option<String>,
    ) -> Self {
        let percent = if total_bytes == 0 {
            None
        } else {
            let pct = ((u128::from(bytes_processed) * 100) / u128::from(total_bytes)).min(100);
            Some(pct as u8)
        };
        Self {
            phase,
            completed_steps,
            total_steps,
            bytes_processed,
            total_bytes: Some(total_bytes),
            percent,
            indeterminate: total_bytes == 0,
            current_item,
        }
    }

    pub fn indeterminate(
        phase: InstallPhase,
        completed_steps: usize,
        total_steps: usize,
        bytes_processed: u64,
        current_item: Option<String>,
    ) -> Self {
        Self {
            phase,
            completed_steps,
            total_steps,
            bytes_processed,
            total_bytes: None,
            percent: None,
            indeterminate: true,
            current_item,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum InstallBlockedReason {
    ProfileLocked,
    ProfileRunning,
    ProfileInvalidState,
    ProfileNeedsRepair,
    ProfileRevisionMismatch,
    PlanStale,
    MissingConfirmations {
        count: usize,
    },
    PlanBlocked,
    ManualDownloadRequired {
        files: Vec<String>,
    },
    UnavailableArtifact {
        files: Vec<String>,
    },
    UnresolvedConflict,
    DistributionRestricted,
    FileNameCollision {
        relative_path: String,
    },
    ProtectedFileConflict {
        relative_path: String,
    },
    InsufficientDiskSpace {
        required_bytes: u64,
        available_bytes: u64,
    },
    UnsafeArchive,
    HashMismatch,
    CorruptedLockfile,
    UnsupportedContentType,
    DatapackWorldRequired,
}

impl InstallBlockedReason {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::ProfileLocked => "profile_locked",
            Self::ProfileRunning => "profile_running",
            Self::ProfileInvalidState => "profile_invalid_state",
            Self::ProfileNeedsRepair => "profile_needs_repair",
            Self::ProfileRevisionMismatch => "profile_revision_mismatch",
            Self::PlanStale => "plan_stale",
            Self::MissingConfirmations { .. } => "missing_confirmations",
            Self::PlanBlocked => "plan_blocked",
            Self::ManualDownloadRequired { .. } => "manual_download_required",
            Self::UnavailableArtifact { .. } => "unavailable_artifact",
            Self::UnresolvedConflict => "unresolved_conflict",
            Self::DistributionRestricted => "distribution_restricted",
            Self::FileNameCollision { .. } => "filename_collision",
            Self::ProtectedFileConflict { .. } => "protected_file_conflict",
            Self::InsufficientDiskSpace { .. } => "insufficient_disk_space",
            Self::UnsafeArchive => "unsafe_archive",
            Self::HashMismatch => "hash_mismatch",
            Self::CorruptedLockfile => "corrupted_lockfile",
            Self::UnsupportedContentType => "unsupported_content_type",
            Self::DatapackWorldRequired => "datapack_world_required",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallFailureDetail {
    pub code: ErrorCode,
    pub message_key: String,
    pub retryable: bool,
    pub blocked_reason: Option<InstallBlockedReason>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallOpCounts {
    pub install: usize,
    pub keep: usize,
    pub upgrade: usize,
    pub downgrade: usize,
    pub replace: usize,
    pub remove: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallTransactionView {
    pub transaction_id: InstallTransactionId,
    pub profile_id: ProfileId,
    pub job_id: Option<JobId>,
    pub source_revision: Uuid,
    pub target_revision: Uuid,
    pub state: InstallTransactionState,
    pub phase: InstallPhase,
    pub commit_stage: CommitStage,
    pub progress: InstallProgress,
    pub counts: InstallOpCounts,
    pub integrity_summary: IntegritySummary,
    pub failure: Option<InstallFailureDetail>,
    pub cancellable: bool,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IntegritySummary {
    pub verified_expected_hash: usize,
    pub local_fingerprint_only: usize,
}

impl IntegritySummary {
    pub fn record(&mut self, level: IntegrityLevel) {
        match level {
            IntegrityLevel::VerifiedExpectedHash => self.verified_expected_hash += 1,
            IntegrityLevel::LocalFingerprintOnly => self.local_fingerprint_only += 1,
            IntegrityLevel::None => {}
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallChangedEvent {
    pub schema_version: u32,
    pub sequence: u64,
    pub timestamp: u64,
    pub entity_id: InstallTransactionId,
    pub transaction: InstallTransactionView,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ProfileLockReason {
    CheckingRecovery,
    Recovering,
    RollingBack,
    FinalizingCommit,
    Installing,
    Running,
    Deleting,
    NeedsRepair,
    Busy,
}

impl ProfileLockReason {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::CheckingRecovery => "checking_recovery",
            Self::Recovering => "recovering",
            Self::RollingBack => "rolling_back",
            Self::FinalizingCommit => "finalizing_commit",
            Self::Installing => "installing",
            Self::Running => "running",
            Self::Deleting => "deleting",
            Self::NeedsRepair => "needs_repair",
            Self::Busy => "busy",
        }
    }

    pub fn message_key(&self) -> &'static str {
        match self {
            Self::CheckingRecovery => "install.lock.checking_recovery",
            Self::Recovering => "install.lock.recovering",
            Self::RollingBack => "install.lock.rolling_back",
            Self::FinalizingCommit => "install.lock.finalizing_commit",
            Self::Installing => "install.lock.installing",
            Self::Running => "install.lock.running",
            Self::Deleting => "install.lock.deleting",
            Self::NeedsRepair => "install.lock.needs_repair",
            Self::Busy => "install.lock.busy",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryDiagnosticCode {
    JournalCorrupted,
    UnsupportedJournalVersion,
    MissingProfileDirectory,
    UnsafeFilesystemRedirect,
    CorruptedLockfile,
    LockfileRevisionMismatch,
    CorruptedLockfileBackup,
    MissingLockfileBackup,
    CorruptedFileBackup,
    MissingFileBackup,
    ExternalFileModification,
    TargetFileHashMismatch,
    UnexpectedTargetFile,
    AmbiguousCommitState,
    OrphanInstallingState,
    InsufficientDiskSpace,
    StorageFailure,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOutcomeKind {
    NoActionNeeded,
    RolledBack,
    RolledForward,
    CleanedOrphanArtifacts,
    NeedsRepair,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileRecoveryStatus {
    CheckingIncomplete,
    Recovering,
    RollingBack,
    FinalizingCommit,
    Recovered,
    NeedsRepair,
}

impl ProfileRecoveryStatus {
    pub fn phase(self) -> InstallPhase {
        match self {
            Self::CheckingIncomplete => InstallPhase::CheckingRecovery,
            Self::Recovering => InstallPhase::Recovering,
            Self::RollingBack => InstallPhase::RollingBack,
            Self::FinalizingCommit => InstallPhase::FinalizingCommit,
            Self::Recovered => InstallPhase::Recovered,
            Self::NeedsRepair => InstallPhase::NeedsRepair,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProfileRecoveryView {
    pub profile_id: ProfileId,
    pub transaction_id: Option<InstallTransactionId>,
    pub status: ProfileRecoveryStatus,
    pub phase: InstallPhase,
    pub profile_state: ProfileState,
    pub commit_stage: Option<CommitStage>,
    pub outcome: Option<RecoveryOutcomeKind>,
    pub lock_reason: Option<ProfileLockReason>,
    pub progress: InstallProgress,
    pub diagnostics: Vec<RecoveryDiagnosticCode>,
    pub failure: Option<InstallFailureDetail>,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecoveryActivitySummary {
    pub checking_count: usize,
    pub recovering_count: usize,
    pub rolling_back_count: usize,
    pub finalizing_commit_count: usize,
    pub recovered_count: usize,
    pub needs_repair_count: usize,
}

impl RecoveryActivitySummary {
    pub fn from_views(views: &[ProfileRecoveryView]) -> Self {
        let mut summary = Self::default();
        for view in views {
            match view.status {
                ProfileRecoveryStatus::CheckingIncomplete => summary.checking_count += 1,
                ProfileRecoveryStatus::Recovering => summary.recovering_count += 1,
                ProfileRecoveryStatus::RollingBack => summary.rolling_back_count += 1,
                ProfileRecoveryStatus::FinalizingCommit => summary.finalizing_commit_count += 1,
                ProfileRecoveryStatus::Recovered => summary.recovered_count += 1,
                ProfileRecoveryStatus::NeedsRepair => summary.needs_repair_count += 1,
            }
        }
        summary
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecoveryActivitySnapshot {
    pub checking_startup: bool,
    pub summary: RecoveryActivitySummary,
    pub profiles: Vec<ProfileRecoveryView>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecoveryChangedEvent {
    pub schema_version: u32,
    pub sequence: u64,
    pub timestamp: u64,
    pub entity_id: ProfileId,
    pub profile: ProfileRecoveryView,
    pub summary: RecoveryActivitySummary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArchiveSafetyLimits {
    pub max_entries: usize,
    pub max_depth: usize,
    pub max_path_len: usize,
    pub max_entry_bytes: u64,
    pub max_total_uncompressed_bytes: u64,
    pub compression_ratio_threshold_bytes: u64,
    pub max_compression_ratio: u64,
}

impl Default for ArchiveSafetyLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_ARCHIVE_ENTRIES,
            max_depth: MAX_ARCHIVE_DEPTH,
            max_path_len: MAX_ARCHIVE_PATH_LEN,
            max_entry_bytes: MAX_ARCHIVE_ENTRY_BYTES,
            max_total_uncompressed_bytes: MAX_ARCHIVE_UNCOMPRESSED_BYTES,
            compression_ratio_threshold_bytes: MAX_ARCHIVE_RATIO_CHECK_THRESHOLD,
            max_compression_ratio: MAX_ARCHIVE_COMPRESSION_RATIO,
        }
    }
}

/// Resolves a strictly validated relative content path under `profiles/<uuid>/game/`
/// using trusted `ContentKind` and validated filename/world name.
pub fn resolve_target_relative_path(
    kind: &ContentKind,
    filename: &str,
    datapack_world: Option<&str>,
) -> Result<String, InstallBlockedReason> {
    if filename.is_empty()
        || filename.len() > MAX_INSTALL_FILENAME_LEN
        || !is_safe_path_component(filename)
        || is_disabled_filename(filename)
    {
        return Err(InstallBlockedReason::UnsafeArchive);
    }

    let rel = match kind {
        ContentKind::Mod => format!("mods/{filename}"),
        ContentKind::ResourcePack => format!("resourcepacks/{filename}"),
        ContentKind::ShaderPack => format!("shaderpacks/{filename}"),
        ContentKind::DataPack => {
            let Some(world) = datapack_world else {
                return Err(InstallBlockedReason::DatapackWorldRequired);
            };
            if world.is_empty()
                || world.len() > MAX_INSTALL_FILENAME_LEN
                || !is_safe_path_component(world)
            {
                return Err(InstallBlockedReason::UnsupportedContentType);
            }
            format!("saves/{world}/datapacks/{filename}")
        }
        ContentKind::World | ContentKind::Modpack | ContentKind::Other(_) => {
            return Err(InstallBlockedReason::UnsupportedContentType);
        }
    };

    if rel.len() > MAX_INSTALL_REL_PATH_LEN {
        return Err(InstallBlockedReason::UnsafeArchive);
    }
    Ok(rel)
}

/// Validates and normalizes a ZIP archive entry path against Zip Slip,
/// drive/UNC prefixes, backslashes, Windows reserved names, NTFS ADS,
/// control characters, depth, and path length.
pub fn validate_archive_entry_path(
    raw_name: &str,
    is_dir: bool,
    limits: &ArchiveSafetyLimits,
) -> Result<(String, Vec<String>), AppError> {
    if raw_name.is_empty()
        || raw_name.len() > limits.max_path_len
        || raw_name.starts_with('/')
        || raw_name.starts_with('\\')
        || raw_name.contains('\\')
        || raw_name.contains("//")
        || raw_name.contains(':')
        || raw_name.chars().any(char::is_control)
    {
        return Err(AppError::new(ErrorCode::UnsafeArchive, "validate_archive"));
    }

    let trimmed = if is_dir {
        raw_name.strip_suffix('/').unwrap_or(raw_name)
    } else {
        if raw_name.ends_with('/') {
            return Err(AppError::new(ErrorCode::UnsafeArchive, "validate_archive"));
        }
        raw_name
    };
    if trimmed.is_empty() {
        return Err(AppError::new(ErrorCode::UnsafeArchive, "validate_archive"));
    }

    let parts: Vec<String> = trimmed.split('/').map(ToOwned::to_owned).collect();
    if parts.len() > limits.max_depth {
        return Err(AppError::new(
            ErrorCode::LocalLimitExceeded,
            "validate_archive",
        ));
    }
    for part in &parts {
        if !is_safe_path_component(part) {
            return Err(AppError::new(ErrorCode::UnsafeArchive, "validate_archive"));
        }
    }
    Ok((trimmed.to_owned(), parts))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiskBudgetInput {
    pub download_bytes_needed: u64,
    pub staging_bytes: u64,
    pub backup_bytes: u64,
    pub lockfile_bytes: u64,
    pub safety_margin_bytes: u64,
}

impl DiskBudgetInput {
    pub fn total_required_bytes(self) -> u64 {
        self.download_bytes_needed
            .saturating_add(self.staging_bytes)
            .saturating_add(self.backup_bytes)
            .saturating_add(self.lockfile_bytes)
            .saturating_add(self.safety_margin_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_and_commit_state_machines_enforce_valid_transitions() {
        assert!(
            InstallTransactionState::Preparing
                .can_transition_to(InstallTransactionState::Downloading)
        );
        assert!(
            InstallTransactionState::Downloading
                .can_transition_to(InstallTransactionState::Verifying)
        );
        assert!(
            InstallTransactionState::Verifying
                .can_transition_to(InstallTransactionState::BackingUp)
        );
        assert!(
            InstallTransactionState::BackingUp.can_transition_to(InstallTransactionState::Applying)
        );
        assert!(
            InstallTransactionState::Applying
                .can_transition_to(InstallTransactionState::Committing)
        );
        assert!(
            InstallTransactionState::Committing
                .can_transition_to(InstallTransactionState::Completed)
        );

        // Cannot jump backwards from Completed or skip directly from Preparing to Completed
        assert!(
            !InstallTransactionState::Preparing
                .can_transition_to(InstallTransactionState::Completed)
        );
        assert!(
            !InstallTransactionState::Completed
                .can_transition_to(InstallTransactionState::RollingBack)
        );
        assert!(
            !InstallTransactionState::NeedsRepair
                .can_transition_to(InstallTransactionState::Completed)
        );

        // Cancellation is allowed pre-commit, forbidden inside Committing/RollingBack
        assert!(InstallTransactionState::Downloading.is_cancellable());
        assert!(InstallTransactionState::Applying.is_cancellable());
        assert!(!InstallTransactionState::Committing.is_cancellable());
        assert!(!InstallTransactionState::RollingBack.is_cancellable());

        assert!(CommitStage::NotStarted.can_transition_to(CommitStage::FsApplied));
        assert!(CommitStage::FsApplied.can_transition_to(CommitStage::LockfileCommitted));
        assert!(CommitStage::LockfileCommitted.can_transition_to(CommitStage::SqliteCommitted));
        assert!(CommitStage::SqliteCommitted.can_transition_to(CommitStage::Finalized));
        assert!(!CommitStage::NotStarted.can_transition_to(CommitStage::Finalized));
    }

    #[test]
    fn target_paths_route_by_content_kind_and_reject_unsafe_inputs() {
        assert_eq!(
            resolve_target_relative_path(&ContentKind::Mod, "sodium.jar", None).unwrap(),
            "mods/sodium.jar"
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::ResourcePack, "pack.zip", None).unwrap(),
            "resourcepacks/pack.zip"
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::ShaderPack, "iris.zip", None).unwrap(),
            "shaderpacks/iris.zip"
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::DataPack, "dp.zip", Some("Survival"))
                .unwrap(),
            "saves/Survival/datapacks/dp.zip"
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::DataPack, "dp.zip", None).unwrap_err(),
            InstallBlockedReason::DatapackWorldRequired
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::Modpack, "pack.mrpack", None).unwrap_err(),
            InstallBlockedReason::UnsupportedContentType
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::Mod, "../evil.jar", None).unwrap_err(),
            InstallBlockedReason::UnsafeArchive
        );
        assert_eq!(
            resolve_target_relative_path(&ContentKind::Mod, "CON.jar", None).unwrap_err(),
            InstallBlockedReason::UnsafeArchive
        );
    }

    #[test]
    fn progress_never_fakes_percent_when_total_is_unknown() {
        let unknown = InstallProgress::indeterminate(
            InstallPhase::Downloading,
            1,
            3,
            4096,
            Some("sodium.jar".into()),
        );
        assert!(unknown.indeterminate);
        assert_eq!(unknown.total_bytes, None);
        assert_eq!(unknown.percent, None);

        let zero_total =
            InstallProgress::determinate_bytes(InstallPhase::Installing, 0, 1, 0, 0, None);
        assert!(zero_total.indeterminate);
        assert_eq!(zero_total.percent, None);

        let known = InstallProgress::determinate_bytes(
            InstallPhase::Downloading,
            1,
            2,
            512,
            1024,
            Some("lib.jar".into()),
        );
        assert!(!known.indeterminate);
        assert_eq!(known.percent, Some(50));
    }

    #[test]
    fn archive_path_validator_blocks_zip_slip_ads_and_reserved_names() {
        let limits = ArchiveSafetyLimits::default();
        assert!(validate_archive_entry_path("fabric.mod.json", false, &limits).is_ok());
        assert!(validate_archive_entry_path("assets/mod/lang/", true, &limits).is_ok());

        for bad in [
            "../evil.txt",
            "a/../../evil.txt",
            "/abs/evil.txt",
            "\\win\\evil.txt",
            "C:evil.txt",
            "dir/CON.txt",
            "dir/file.txt:ads",
            "dir/trailing.",
            "dir/trailing ",
        ] {
            assert!(
                validate_archive_entry_path(bad, false, &limits).is_err(),
                "expected archive entry {bad} to be rejected"
            );
        }
    }

    #[test]
    fn recovery_dto_and_state_machine_cover_all_recovery_phases() {
        assert!(
            InstallTransactionState::Preparing
                .can_transition_to(InstallTransactionState::RollingBack)
        );
        assert!(
            InstallTransactionState::Downloading
                .can_transition_to(InstallTransactionState::NeedsRepair)
        );
        assert!(
            InstallTransactionState::NeedsRepair
                .can_transition_to(InstallTransactionState::Committing)
        );
        assert!(
            InstallTransactionState::NeedsRepair
                .can_transition_to(InstallTransactionState::RollingBack)
        );
        assert!(
            !InstallTransactionState::NeedsRepair
                .can_transition_to(InstallTransactionState::Completed)
        );

        let pid = ProfileId::generate();
        let views = vec![
            ProfileRecoveryView {
                profile_id: pid,
                transaction_id: None,
                status: ProfileRecoveryStatus::CheckingIncomplete,
                phase: ProfileRecoveryStatus::CheckingIncomplete.phase(),
                profile_state: ProfileState::Installing,
                commit_stage: None,
                outcome: None,
                lock_reason: Some(ProfileLockReason::CheckingRecovery),
                progress: InstallProgress::indeterminate(
                    InstallPhase::CheckingRecovery,
                    0,
                    1,
                    0,
                    None,
                ),
                diagnostics: Vec::new(),
                failure: None,
                updated_at: "2026-12-10T00:00:00Z".into(),
            },
            ProfileRecoveryView {
                profile_id: ProfileId::generate(),
                transaction_id: None,
                status: ProfileRecoveryStatus::NeedsRepair,
                phase: ProfileRecoveryStatus::NeedsRepair.phase(),
                profile_state: ProfileState::NeedsRepair,
                commit_stage: Some(CommitStage::FsApplied),
                outcome: Some(RecoveryOutcomeKind::NeedsRepair),
                lock_reason: Some(ProfileLockReason::NeedsRepair),
                progress: InstallProgress::indeterminate(InstallPhase::NeedsRepair, 0, 1, 0, None),
                diagnostics: vec![RecoveryDiagnosticCode::CorruptedFileBackup],
                failure: None,
                updated_at: "2026-12-10T00:00:00Z".into(),
            },
        ];
        let summary = RecoveryActivitySummary::from_views(&views);
        assert_eq!(summary.checking_count, 1);
        assert_eq!(summary.needs_repair_count, 1);
        assert_eq!(
            ProfileLockReason::FinalizingCommit.message_key(),
            "install.lock.finalizing_commit"
        );
    }
}
