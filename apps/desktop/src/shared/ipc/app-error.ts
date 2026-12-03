const errorDetails = {
  INVALID_REQUEST: { message_key: "error.invalid_request", retryable: false },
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

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function normalizeIpcError(value: unknown): AppError {
  if (
    isRecord(value) &&
    value.code === "INVALID_REQUEST" &&
    value.message_key === errorDetails.INVALID_REQUEST.message_key &&
    value.retryable === false &&
    isRecord(value.params) &&
    Object.keys(value.params).length === 0 &&
    typeof value.correlation_id === "string" &&
    /^ipc-[1-9][0-9]{0,19}$/.test(value.correlation_id)
  ) {
    return createAppError("INVALID_REQUEST", value.correlation_id);
  }
  return createAppError("IPC_UNAVAILABLE");
}
