const errorDetails = {
  INVALID_REQUEST: { message_key: "error.invalid_request", retryable: false },
  PATH_INVALID: { message_key: "error.path_invalid", retryable: false },
  STORAGE_UNAVAILABLE: {
    message_key: "error.storage_unavailable",
    retryable: false,
  },
  STORAGE_MIGRATION_FAILED: {
    message_key: "error.storage_migration_failed",
    retryable: false,
  },
  SETTINGS_INVALID: { message_key: "error.settings_invalid", retryable: false },
  SETTINGS_READ_FAILED: {
    message_key: "error.settings_read_failed",
    retryable: true,
  },
  SETTINGS_WRITE_FAILED: {
    message_key: "error.settings_write_failed",
    retryable: false,
  },
  INVALID_SETTINGS_RESPONSE: {
    message_key: "error.invalid_settings_response",
    retryable: false,
  },
  JOB_NOT_FOUND: { message_key: "error.job_not_found", retryable: false },
  JOB_CAPACITY: { message_key: "error.job_capacity", retryable: true },
  JOB_UNAVAILABLE: { message_key: "error.job_unavailable", retryable: false },
  JOB_FAILED: { message_key: "error.job_failed", retryable: false },
  JOB_INTERRUPTED: { message_key: "error.job_interrupted", retryable: false },
  PROVIDER_UNSUPPORTED: {
    message_key: "error.provider_unsupported",
    retryable: false,
  },
  PROVIDER_DISABLED: {
    message_key: "error.provider_disabled",
    retryable: false,
  },
  PROVIDER_ACCESS_DENIED: {
    message_key: "error.provider_access_denied",
    retryable: false,
  },
  PROVIDER_NOT_FOUND: {
    message_key: "error.provider_not_found",
    retryable: false,
  },
  PROVIDER_RATE_LIMITED: {
    message_key: "error.provider_rate_limited",
    retryable: false,
  },
  PROVIDER_UNAVAILABLE: {
    message_key: "error.provider_unavailable",
    retryable: true,
  },
  PROVIDER_INVALID_RESPONSE: {
    message_key: "error.provider_invalid_response",
    retryable: false,
  },
  PROVIDER_CANCELLED: {
    message_key: "error.provider_cancelled",
    retryable: false,
  },
  LOCAL_READ_FAILED: {
    message_key: "error.local_read_failed",
    retryable: false,
  },
  UNSAFE_ARCHIVE: { message_key: "error.unsafe_archive", retryable: false },
  LOCAL_LIMIT_EXCEEDED: {
    message_key: "error.local_limit_exceeded",
    retryable: false,
  },
  PROFILE_NOT_FOUND: {
    message_key: "error.profile_not_found",
    retryable: false,
  },
  PROFILE_LOCKED: {
    message_key: "error.profile_locked",
    retryable: true,
  },
  PROFILE_REVISION_MISMATCH: {
    message_key: "error.profile_revision_mismatch",
    retryable: false,
  },
  PROFILE_INVALID_STATE: {
    message_key: "error.profile_invalid_state",
    retryable: false,
  },
  PROFILE_STORAGE_FAILED: {
    message_key: "error.profile_storage_failed",
    retryable: false,
  },
  DRAFT_STORAGE_FAILED: {
    message_key: "error.draft_storage_failed",
    retryable: false,
  },
  FILE_RESTRICTED: {
    message_key: "error.file_restricted",
    retryable: false,
  },
  HASH_MISMATCH: {
    message_key: "error.hash_mismatch",
    retryable: false,
  },
  DISK_FULL: {
    message_key: "error.disk_full",
    retryable: false,
  },
  DOWNLOAD_NOT_FOUND: {
    message_key: "error.download_not_found",
    retryable: false,
  },
  DOWNLOAD_CAPACITY: {
    message_key: "error.download_capacity",
    retryable: true,
  },
  DOWNLOAD_INVALID_STATE: {
    message_key: "error.download_invalid_state",
    retryable: false,
  },
  DOWNLOAD_STORAGE_FAILED: {
    message_key: "error.download_storage_failed",
    retryable: false,
  },
  PLAN_STALE: { message_key: "error.plan_stale", retryable: false },
  INSTALL_CONFLICT: {
    message_key: "error.install_conflict",
    retryable: false,
  },
  INSTALL_STORAGE_FAILED: {
    message_key: "error.install_storage_failed",
    retryable: false,
  },
  PROFILE_NEEDS_REPAIR: {
    message_key: "error.profile_needs_repair",
    retryable: false,
  },
  INVALID_DRAFT_RESPONSE: {
    message_key: "error.invalid_draft_response",
    retryable: false,
  },
  INVALID_PROFILE_RESPONSE: {
    message_key: "error.invalid_profile_response",
    retryable: false,
  },
  INVALID_JOB_RESPONSE: {
    message_key: "error.invalid_job_response",
    retryable: false,
  },
  IPC_UNAVAILABLE: { message_key: "error.ipc_unavailable", retryable: true },
  INVALID_APP_INFO: { message_key: "error.invalid_app_info", retryable: false },
  UI_FAILURE: { message_key: "error.ui_failure", retryable: true },
} as const;

type ErrorCode = keyof typeof errorDetails;

export interface AppError {
  code: ErrorCode;
  message_key: (typeof errorDetails)[ErrorCode]["message_key"];
  params: Readonly<Record<string, never>>;
  retryable: boolean;
  correlation_id: string | null;
}

export type IpcResult<T> =
  { ok: true; data: T } | { ok: false; error: AppError };

export function createAppError(
  code: ErrorCode,
  correlationId: string | null = null,
): AppError {
  return {
    code,
    ...errorDetails[code],
    params: {},
    correlation_id: correlationId,
  };
}

export function appErrorFromCode(code: unknown): AppError {
  if (typeof code === "string" && Object.hasOwn(errorDetails, code)) {
    return createAppError(code as keyof typeof errorDetails);
  }
  return createAppError("JOB_FAILED");
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function normalizeIpcError(value: unknown): AppError {
  return parseNativeAppError(value) ?? createAppError("IPC_UNAVAILABLE");
}

export function parseNativeAppError(value: unknown): AppError | undefined {
  if (!isRecord(value)) return undefined;
  const { code } = value;
  if (
    (code === "INVALID_REQUEST" ||
      code === "PATH_INVALID" ||
      code === "STORAGE_UNAVAILABLE" ||
      code === "STORAGE_MIGRATION_FAILED" ||
      code === "SETTINGS_INVALID" ||
      code === "SETTINGS_READ_FAILED" ||
      code === "SETTINGS_WRITE_FAILED" ||
      code === "JOB_NOT_FOUND" ||
      code === "JOB_CAPACITY" ||
      code === "JOB_UNAVAILABLE" ||
      code === "JOB_FAILED" ||
      code === "JOB_INTERRUPTED" ||
      code === "PROVIDER_UNSUPPORTED" ||
      code === "PROVIDER_DISABLED" ||
      code === "PROVIDER_ACCESS_DENIED" ||
      code === "PROVIDER_NOT_FOUND" ||
      code === "PROVIDER_RATE_LIMITED" ||
      code === "PROVIDER_UNAVAILABLE" ||
      code === "PROVIDER_INVALID_RESPONSE" ||
      code === "PROVIDER_CANCELLED" ||
      code === "LOCAL_READ_FAILED" ||
      code === "UNSAFE_ARCHIVE" ||
      code === "LOCAL_LIMIT_EXCEEDED" ||
      code === "PROFILE_NOT_FOUND" ||
      code === "PROFILE_LOCKED" ||
      code === "PROFILE_REVISION_MISMATCH" ||
      code === "PROFILE_INVALID_STATE" ||
      code === "PROFILE_STORAGE_FAILED" ||
      code === "DRAFT_STORAGE_FAILED" ||
      code === "FILE_RESTRICTED" ||
      code === "HASH_MISMATCH" ||
      code === "DISK_FULL" ||
      code === "DOWNLOAD_NOT_FOUND" ||
      code === "DOWNLOAD_CAPACITY" ||
      code === "DOWNLOAD_INVALID_STATE" ||
      code === "DOWNLOAD_STORAGE_FAILED" ||
      code === "PLAN_STALE" ||
      code === "INSTALL_CONFLICT" ||
      code === "INSTALL_STORAGE_FAILED" ||
      code === "PROFILE_NEEDS_REPAIR") &&
    value.message_key === errorDetails[code].message_key &&
    value.retryable === errorDetails[code].retryable &&
    isRecord(value.params) &&
    Object.keys(value.params).length === 0 &&
    typeof value.correlation_id === "string" &&
    /^ipc-[1-9][0-9]{0,19}$/.test(value.correlation_id)
  ) {
    return createAppError(code, value.correlation_id);
  }
  return undefined;
}
