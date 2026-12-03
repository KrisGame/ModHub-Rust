import { useEffect, useState } from "react";
import { createAppError } from "../ipc/app-error";
import type { IpcResult } from "../ipc/app-error";

export function useRequest<T>(
  request: () => Promise<IpcResult<T>>,
  { keepResultOnRetry = false } = {},
) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<IpcResult<T> | null>(null);

  useEffect(() => {
    let current = true;

    async function run() {
      let next: IpcResult<T>;
      try {
        next = await request();
      } catch {
        next = { ok: false, error: createAppError("UI_FAILURE") };
      }
      if (current) setResult(next);
    }

    void run();
    return () => {
      current = false;
    };
  }, [request, attempt]);

  function retry() {
    if (result === null || result.ok || !result.error.retryable) return;
    if (!keepResultOnRetry) setResult(null);
    setAttempt((previous) => previous + 1);
  }

  return { result, retry };
}
