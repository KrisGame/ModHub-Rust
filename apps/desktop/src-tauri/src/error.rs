use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

static NEXT_CORRELATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum ErrorCode {
    InvalidRequest,
    PathInvalid,
    StorageUnavailable,
    StorageMigrationFailed,
}

#[derive(Debug, Serialize)]
struct ErrorParams {}

#[derive(Debug, Serialize)]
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

    fn new(code: ErrorCode, operation: &'static str) -> Self {
        let (label, message_key) = match code {
            ErrorCode::InvalidRequest => ("INVALID_REQUEST", "error.invalid_request"),
            ErrorCode::PathInvalid => ("PATH_INVALID", "error.path_invalid"),
            ErrorCode::StorageUnavailable => ("STORAGE_UNAVAILABLE", "error.storage_unavailable"),
            ErrorCode::StorageMigrationFailed => {
                ("STORAGE_MIGRATION_FAILED", "error.storage_migration_failed")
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
        Self {
            code,
            message_key,
            params: ErrorParams {},
            retryable: false,
            correlation_id,
        }
    }
}
