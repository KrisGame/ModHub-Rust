import { useEffect, useState } from "react";
import { createAppError } from "../ipc/app-error";
import type { IpcResult } from "../ipc/app-error";

export function useRequest<T>(
  request: (signal: AbortSignal) => Promise<IpcResult<T> | null>,
  {
    keepResultOnRetry = false,
    resetOnRequestChange = false,
    refreshKey = 0,
  } = {},
) {
  const [attempt, setAttempt] = useState(0);
  const [completed, setCompleted] = useState<{
    request: typeof request;
    result: IpcResult<T>;
  }>();
  const result =
    completed && (!resetOnRequestChange || completed.request === request)
      ? completed.result
      : null;

  useEffect(() => {
    const requestScope = new AbortController();

    async function run() {
      let next: IpcResult<T> | null;
      try {
        next = await request(requestScope.signal);
      } catch {
        next = { ok: false, error: createAppError("UI_FAILURE") };
      }
      if (next !== null && !requestScope.signal.aborted) {
        setCompleted({ request, result: next });
      }
    }

    void run();
    return () => requestScope.abort();
  }, [request, attempt, refreshKey]);

  function retry() {
    if (result === null || result.ok || !result.error.retryable) return;
    if (!keepResultOnRetry) setCompleted(undefined);
    setAttempt((previous) => previous + 1);
  }

  return { result, retry };
}
