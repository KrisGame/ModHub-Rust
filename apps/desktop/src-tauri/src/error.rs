use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

static NEXT_CORRELATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum ErrorCode {
    InvalidRequest,
    PathInvalid,
    StorageUnavailable,
    StorageMigrationFailed,
    SettingsInvalid,
    SettingsReadFailed,
    SettingsWriteFailed,
}

#[derive(Clone, Debug, Serialize)]
struct ErrorParams {}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AppError {
    code: ErrorCode,
    message_key: &'static str,
    params: ErrorParams,
    retryable: bool,
    correlation_id: String,
}

impl AppError {
    pub(crate) fn invalid_request(command: &'static str) -> Self {
        Self::new(ErrorCode::InvalidRequest, command)
    }

    pub(crate) fn storage(code: ErrorCode) -> Self {
        Self::new(code, "storage_startup")
    }

    pub(crate) fn new(code: ErrorCode, operation: &'static str) -> Self {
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
        let retryable = matches!(code, ErrorCode::SettingsReadFailed);
        Self {
            code,
            message_key,
            params: ErrorParams {},
            retryable,
            correlation_id,
        }
    }
}
