use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static NEXT_CORRELATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidRequest,
    PathInvalid,
    StorageUnavailable,
    StorageMigrationFailed,
    SettingsInvalid,
    SettingsReadFailed,
    SettingsWriteFailed,
    JobNotFound,
    JobCapacity,
    JobUnavailable,
    JobFailed,
    JobInterrupted,
    ProviderUnsupported,
    ProviderDisabled,
    ProviderAccessDenied,
    ProviderNotFound,
    ProviderRateLimited,
    ProviderUnavailable,
    ProviderInvalidResponse,
    ProviderCancelled,
    LocalReadFailed,
    UnsafeArchive,
    LocalLimitExceeded,
    ProfileNotFound,
    ProfileLocked,
    ProfileRevisionMismatch,
    ProfileInvalidState,
    ProfileStorageFailed,
    DraftStorageFailed,
    FileRestricted,
    HashMismatch,
    DiskFull,
    DownloadNotFound,
    DownloadCapacity,
    DownloadInvalidState,
    DownloadStorageFailed,
    PlanStale,
    InstallConflict,
    InstallStorageFailed,
    ProfileNeedsRepair,
}

#[derive(Clone, Debug, Serialize)]
struct ErrorParams {}

#[derive(Clone, Debug, Serialize)]
pub struct AppError {
    code: ErrorCode,
    message_key: &'static str,
    params: ErrorParams,
    retryable: bool,
    correlation_id: String,
}

impl ErrorCode {
    pub fn message_key(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "error.invalid_request",
            ErrorCode::PathInvalid => "error.path_invalid",
            ErrorCode::StorageUnavailable => "error.storage_unavailable",
            ErrorCode::StorageMigrationFailed => "error.storage_migration_failed",
            ErrorCode::SettingsInvalid => "error.settings_invalid",
            ErrorCode::SettingsReadFailed => "error.settings_read_failed",
            ErrorCode::SettingsWriteFailed => "error.settings_write_failed",
            ErrorCode::JobNotFound => "error.job_not_found",
            ErrorCode::JobCapacity => "error.job_capacity",
            ErrorCode::JobUnavailable => "error.job_unavailable",
            ErrorCode::JobFailed => "error.job_failed",
            ErrorCode::JobInterrupted => "error.job_interrupted",
            ErrorCode::ProviderUnsupported => "error.provider_unsupported",
            ErrorCode::ProviderDisabled => "error.provider_disabled",
            ErrorCode::ProviderAccessDenied => "error.provider_access_denied",
            ErrorCode::ProviderNotFound => "error.provider_not_found",
            ErrorCode::ProviderRateLimited => "error.provider_rate_limited",
            ErrorCode::ProviderUnavailable => "error.provider_unavailable",
            ErrorCode::ProviderInvalidResponse => "error.provider_invalid_response",
            ErrorCode::ProviderCancelled => "error.provider_cancelled",
            ErrorCode::LocalReadFailed => "error.local_read_failed",
            ErrorCode::UnsafeArchive => "error.unsafe_archive",
            ErrorCode::LocalLimitExceeded => "error.local_limit_exceeded",
            ErrorCode::ProfileNotFound => "error.profile_not_found",
            ErrorCode::ProfileLocked => "error.profile_locked",
            ErrorCode::ProfileRevisionMismatch => "error.profile_revision_mismatch",
            ErrorCode::ProfileInvalidState => "error.profile_invalid_state",
            ErrorCode::ProfileStorageFailed => "error.profile_storage_failed",
            ErrorCode::DraftStorageFailed => "error.draft_storage_failed",
            ErrorCode::FileRestricted => "error.file_restricted",
            ErrorCode::HashMismatch => "error.hash_mismatch",
            ErrorCode::DiskFull => "error.disk_full",
            ErrorCode::DownloadNotFound => "error.download_not_found",
            ErrorCode::DownloadCapacity => "error.download_capacity",
            ErrorCode::DownloadInvalidState => "error.download_invalid_state",
            ErrorCode::DownloadStorageFailed => "error.download_storage_failed",
            ErrorCode::PlanStale => "error.plan_stale",
            ErrorCode::InstallConflict => "error.install_conflict",
            ErrorCode::InstallStorageFailed => "error.install_storage_failed",
            ErrorCode::ProfileNeedsRepair => "error.profile_needs_repair",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "INVALID_REQUEST",
            ErrorCode::PathInvalid => "PATH_INVALID",
            ErrorCode::StorageUnavailable => "STORAGE_UNAVAILABLE",
            ErrorCode::StorageMigrationFailed => "STORAGE_MIGRATION_FAILED",
            ErrorCode::SettingsInvalid => "SETTINGS_INVALID",
            ErrorCode::SettingsReadFailed => "SETTINGS_READ_FAILED",
            ErrorCode::SettingsWriteFailed => "SETTINGS_WRITE_FAILED",
            ErrorCode::JobNotFound => "JOB_NOT_FOUND",
            ErrorCode::JobCapacity => "JOB_CAPACITY",
            ErrorCode::JobUnavailable => "JOB_UNAVAILABLE",
            ErrorCode::JobFailed => "JOB_FAILED",
            ErrorCode::JobInterrupted => "JOB_INTERRUPTED",
            ErrorCode::ProviderUnsupported => "PROVIDER_UNSUPPORTED",
            ErrorCode::ProviderDisabled => "PROVIDER_DISABLED",
            ErrorCode::ProviderAccessDenied => "PROVIDER_ACCESS_DENIED",
            ErrorCode::ProviderNotFound => "PROVIDER_NOT_FOUND",
            ErrorCode::ProviderRateLimited => "PROVIDER_RATE_LIMITED",
            ErrorCode::ProviderUnavailable => "PROVIDER_UNAVAILABLE",
            ErrorCode::ProviderInvalidResponse => "PROVIDER_INVALID_RESPONSE",
            ErrorCode::ProviderCancelled => "PROVIDER_CANCELLED",
            ErrorCode::LocalReadFailed => "LOCAL_READ_FAILED",
            ErrorCode::UnsafeArchive => "UNSAFE_ARCHIVE",
            ErrorCode::LocalLimitExceeded => "LOCAL_LIMIT_EXCEEDED",
            ErrorCode::ProfileNotFound => "PROFILE_NOT_FOUND",
            ErrorCode::ProfileLocked => "PROFILE_LOCKED",
            ErrorCode::ProfileRevisionMismatch => "PROFILE_REVISION_MISMATCH",
            ErrorCode::ProfileInvalidState => "PROFILE_INVALID_STATE",
            ErrorCode::ProfileStorageFailed => "PROFILE_STORAGE_FAILED",
            ErrorCode::DraftStorageFailed => "DRAFT_STORAGE_FAILED",
            ErrorCode::FileRestricted => "FILE_RESTRICTED",
            ErrorCode::HashMismatch => "HASH_MISMATCH",
            ErrorCode::DiskFull => "DISK_FULL",
            ErrorCode::DownloadNotFound => "DOWNLOAD_NOT_FOUND",
            ErrorCode::DownloadCapacity => "DOWNLOAD_CAPACITY",
            ErrorCode::DownloadInvalidState => "DOWNLOAD_INVALID_STATE",
            ErrorCode::DownloadStorageFailed => "DOWNLOAD_STORAGE_FAILED",
            ErrorCode::PlanStale => "PLAN_STALE",
            ErrorCode::InstallConflict => "INSTALL_CONFLICT",
            ErrorCode::InstallStorageFailed => "INSTALL_STORAGE_FAILED",
            ErrorCode::ProfileNeedsRepair => "PROFILE_NEEDS_REPAIR",
        }
    }
}

impl AppError {
    pub fn invalid_request(command: &'static str) -> Self {
        Self::new(ErrorCode::InvalidRequest, command)
    }

    pub fn storage(code: ErrorCode) -> Self {
        Self::new(code, "storage_startup")
    }

    pub fn new(code: ErrorCode, operation: &'static str) -> Self {
        let label = code.label();
        let message_key = code.message_key();
        let correlation_id = format!(
            "ipc-{}",
            NEXT_CORRELATION_ID.fetch_add(1, Ordering::Relaxed)
        );
        tracing::warn!(
            operation,
            code = label,
            correlation_id,
            "ModHub operation failed"
        );
        let retryable = matches!(
            code,
            ErrorCode::SettingsReadFailed
                | ErrorCode::JobCapacity
                | ErrorCode::ProviderUnavailable
                | ErrorCode::ProfileLocked
                | ErrorCode::DownloadCapacity
        );
        Self {
            code,
            message_key,
            params: ErrorParams {},
            retryable,
            correlation_id,
        }
    }
}
