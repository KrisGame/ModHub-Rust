import { useEffect, useState } from "react";
import { createAppError } from "../ipc/app-error";
import type { IpcResult } from "../ipc/app-error";

export function useRequest<T>(
  request: (signal: AbortSignal) => Promise<IpcResult<T>>,
  { keepResultOnRetry = false } = {},
) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<IpcResult<T> | null>(null);

  useEffect(() => {
    const requestScope = new AbortController();

    async function run() {
      let next: IpcResult<T>;
      try {
        next = await request(requestScope.signal);
      } catch {
        next = { ok: false, error: createAppError("UI_FAILURE") };
      }
      if (!requestScope.signal.aborted) setResult(next);
    }

    void run();
    return () => requestScope.abort();
  }, [request, attempt]);

  function retry() {
    if (result === null || result.ok || !result.error.retryable) return;
    if (!keepResultOnRetry) setResult(null);
    setAttempt((previous) => previous + 1);
  }

  return { result, retry };
}
