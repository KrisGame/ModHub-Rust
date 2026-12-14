import { useSyncExternalStore } from "react";
import type { PreflightStage } from "../shared/ipc/preview";

const listeners = new Set<() => void>();
let stage: PreflightStage | undefined;
export function reportPreflight(next?: PreflightStage) {
  stage = next;
  for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function usePreflightLabel() {
  const current = useSyncExternalStore(
    subscribe,
    () => stage,
    () => undefined,
  );
  return current ? (`preflight.${current}` as const) : undefined;
}
