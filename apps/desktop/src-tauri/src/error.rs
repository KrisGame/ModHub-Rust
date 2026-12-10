use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

static NEXT_CORRELATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Serialize)]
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

impl AppError {
    pub fn invalid_request(command: &'static str) -> Self {
        Self::new(ErrorCode::InvalidRequest, command)
    }

    pub fn storage(code: ErrorCode) -> Self {
        Self::new(code, "storage_startup")
    }

    pub fn new(code: ErrorCode, operation: &'static str) -> Self {
        let (label, message_key) = match code {
            ErrorCode::InvalidRequest => ("INVALID_REQUEST", "error.invalid_request"),
            ErrorCode::PathInvalid => ("PATH_INVALID", "error.path_invalid"),
            ErrorCode::StorageUnavailable => ("STORAGE_UNAVAILABLE", "error.storage_unavailable"),
            ErrorCode::StorageMigrationFailed => {
                ("STORAGE_MIGRATION_FAILED", "error.storage_migration_failed")
            }
            ErrorCode::SettingsInvalid => ("SETTINGS_INVALID", "error.settings_invalid"),
            ErrorCode::SettingsReadFailed => ("SETTINGS_READ_FAILED", "error.settings_read_failed"),
            ErrorCode::SettingsWriteFailed => {
                ("SETTINGS_WRITE_FAILED", "error.settings_write_failed")
            }
            ErrorCode::JobNotFound => ("JOB_NOT_FOUND", "error.job_not_found"),
            ErrorCode::JobCapacity => ("JOB_CAPACITY", "error.job_capacity"),
            ErrorCode::JobUnavailable => ("JOB_UNAVAILABLE", "error.job_unavailable"),
            ErrorCode::JobFailed => ("JOB_FAILED", "error.job_failed"),
            ErrorCode::JobInterrupted => ("JOB_INTERRUPTED", "error.job_interrupted"),
            ErrorCode::ProviderUnsupported => {
                ("PROVIDER_UNSUPPORTED", "error.provider_unsupported")
            }
            ErrorCode::ProviderDisabled => ("PROVIDER_DISABLED", "error.provider_disabled"),
            ErrorCode::ProviderAccessDenied => {
                ("PROVIDER_ACCESS_DENIED", "error.provider_access_denied")
            }
            ErrorCode::ProviderNotFound => ("PROVIDER_NOT_FOUND", "error.provider_not_found"),
            ErrorCode::ProviderRateLimited => {
                ("PROVIDER_RATE_LIMITED", "error.provider_rate_limited")
            }
            ErrorCode::ProviderUnavailable => {
                ("PROVIDER_UNAVAILABLE", "error.provider_unavailable")
            }
            ErrorCode::ProviderInvalidResponse => (
                "PROVIDER_INVALID_RESPONSE",
                "error.provider_invalid_response",
            ),
            ErrorCode::ProviderCancelled => ("PROVIDER_CANCELLED", "error.provider_cancelled"),
            ErrorCode::LocalReadFailed => ("LOCAL_READ_FAILED", "error.local_read_failed"),
            ErrorCode::UnsafeArchive => ("UNSAFE_ARCHIVE", "error.unsafe_archive"),
            ErrorCode::LocalLimitExceeded => ("LOCAL_LIMIT_EXCEEDED", "error.local_limit_exceeded"),
            ErrorCode::ProfileNotFound => ("PROFILE_NOT_FOUND", "error.profile_not_found"),
            ErrorCode::ProfileLocked => ("PROFILE_LOCKED", "error.profile_locked"),
            ErrorCode::ProfileRevisionMismatch => (
                "PROFILE_REVISION_MISMATCH",
                "error.profile_revision_mismatch",
            ),
            ErrorCode::ProfileInvalidState => {
                ("PROFILE_INVALID_STATE", "error.profile_invalid_state")
            }
            ErrorCode::ProfileStorageFailed => {
                ("PROFILE_STORAGE_FAILED", "error.profile_storage_failed")
            }
            ErrorCode::DraftStorageFailed => ("DRAFT_STORAGE_FAILED", "error.draft_storage_failed"),
        };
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
