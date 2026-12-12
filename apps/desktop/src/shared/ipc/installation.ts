import { invoke } from "@tauri-apps/api/core";
import { listenActivityEvent } from "./activity-events";
import {
  isRecord,
  normalizeIpcError,
  createAppError,
  type IpcResult,
} from "./app-error";
import { INSTALL_CHANGED_EVENT } from "./install";
import { isTransactionView, type InstallTransactionView } from "./updates";
import type { FreshnessSnapshotDto } from "./preview";

export interface ApplyRequest {
  plan_id: string;
  profile_id: string;
  expected: FreshnessSnapshotDto;
}
export function matchesRun(
  view: unknown,
  args: ApplyRequest,
): view is InstallTransactionView {
  return (
    isTransactionView(view) &&
    view.profile_id === args.profile_id &&
    view.source_revision === args.expected.profile_revision &&
    typeof view.cancellable === "boolean" &&
    typeof view.phase === "string"
  );
}
export async function applyInstallation(
  args: ApplyRequest,
  report: (view: InstallTransactionView) => void,
): Promise<IpcResult<InstallTransactionView>> {
  let off: (() => void) | undefined;
  let id: string | undefined;
  let last = -1;
  try {
    off = await listenActivityEvent(INSTALL_CHANGED_EVENT, (payload) => {
      if (
        !isRecord(payload) ||
        typeof payload.sequence !== "number" ||
        payload.sequence <= last ||
        !matchesRun(payload.transaction, args)
      )
        return;
      const view = payload.transaction;
      if (id && id !== view.transaction_id) return;
      id = view.transaction_id;
      last = payload.sequence;
      report(view);
    });
    const view = await invoke<unknown>("apply_installation", {
      plan_id: args.plan_id,
      profile_id: args.profile_id,
      expected: args.expected,
    });
    if (!matchesRun(view, args) || (id && id !== view.transaction_id))
      return { ok: false, error: createAppError("UI_FAILURE") };
    report(view);
    if (
      view.state !== "completed" ||
      view.phase !== "completed" ||
      view.commit_stage !== "finalized"
    )
      return {
        ok: false,
        error: createAppError("UI_FAILURE"),
      };
    return { ok: true, data: view };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  } finally {
    off?.();
  }
}
export async function cancelInstallation(
  plan_id: string,
  transaction_id: string,
) {
  try {
    return await invoke<boolean>("cancel_installation", {
      plan_id,
      transaction_id,
    });
  } catch {
    return false;
  }
}
