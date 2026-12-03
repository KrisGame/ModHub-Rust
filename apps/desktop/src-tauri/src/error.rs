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
        let retryable = matches!(code, ErrorCode::SettingsReadFailed | ErrorCode::JobCapacity);
        Self {
            code,
            message_key,
            params: ErrorParams {},
            retryable,
            correlation_id,
        }
    }
}
