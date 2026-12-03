use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

static NEXT_CORRELATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ErrorCode {
    InvalidRequest,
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
        let sequence = NEXT_CORRELATION_ID.fetch_add(1, Ordering::Relaxed);
        let correlation_id = format!("ipc-{sequence}");
        tracing::warn!(
            command,
            code = "INVALID_REQUEST",
            correlation_id,
            "IPC request rejected"
        );
        Self {
            code: ErrorCode::InvalidRequest,
            message_key: "error.invalid_request",
            params: ErrorParams {},
            retryable: false,
            correlation_id,
        }
    }
}
