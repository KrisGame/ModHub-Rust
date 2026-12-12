import { useSyncExternalStore } from "react";
import {
  getActivitySnapshot,
  type ActivityDownload,
  type ActivitySnapshot,
} from "../shared/ipc/activity";
import { listenActivityEvent } from "../shared/ipc/activity-events";
import {
  createAppError,
  isRecord,
  type AppError,
} from "../shared/ipc/app-error";
import {
  INSTALL_CHANGED_EVENT,
  RECOVERY_CHANGED_EVENT,
  toGlobalActivityRecoveryItems,
} from "../shared/ipc/install";
import { installPhaseMessageKey } from "../shared/ipc/updates";
import type { TranslationKey } from "../shared/i18n/messages";
import { buildGlobalActivityPanelState } from "./profile-updates";

const events = [
  "job:changed",
  "download:changed",
  INSTALL_CHANGED_EVENT,
  RECOVERY_CHANGED_EVENT,
];
export const activityGroups = [
  "active",
  "waiting",
  "paused",
  "attention",
  "recent",
] as const;
export type ActivityGroup = (typeof activityGroups)[number];

export function downloadGroup(row: ActivityDownload): ActivityGroup {
  switch (row.state) {
    case "queued":
    case "retry_wait":
      return "waiting";
    case "paused":
      return "paused";
    case "failed":
    case "waiting_for_user":
      return "attention";
    case "completed":
    case "cancelled":
      return "recent";
    default:
      return "active";
  }
}

export function activityModel(snapshot: ActivitySnapshot) {
  const { installs, recovery, downloads, jobs, coordinatorJobs } = snapshot;
  const panel = buildGlobalActivityPanelState(
    installs.map((item) => ({
      transactionId: item.transaction_id,
      profileId: item.profile_id,
      phase: item.phase,
      phaseKey: installPhaseMessageKey(item.phase),
      indeterminate: item.percent === null,
      percent: item.percent,
      currentItem: null,
      cancellable: item.cancellable,
    })),
    recovery ? toGlobalActivityRecoveryItems(recovery) : [],
  );
  const internalJobs = new Set([
    ...coordinatorJobs,
    ...installs.map((item) => item.job_id),
  ]);
  const activeJobs = jobs.jobs.filter(
    ({ id, state }) =>
      !internalJobs.has(id) &&
      (state.status === "running" || state.status === "cancelling"),
  );
  const byGroup = { active: 0, waiting: 0, paused: 0, attention: 0, recent: 0 };
  for (const row of downloads ?? []) byGroup[downloadGroup(row)]++;
  return { ...panel, byGroup, activeJobs };
}

function outcomes(snapshot: ActivitySnapshot): Map<string, TranslationKey> {
  const result = new Map<string, TranslationKey>();
  for (const item of snapshot.installs) {
    if (
      item.state === "completed" ||
      item.state === "failed" ||
      item.state === "needs_repair" ||
      item.state === "rolled_back"
    ) {
      result.set(
        `install/${item.transaction_id}/${item.state}`,
        item.state === "rolled_back"
          ? "activity.rolledBack"
          : installPhaseMessageKey(item.phase),
      );
    }
  }
  for (const view of snapshot.recovery?.profiles ?? []) {
    if (view.status === "needs_repair" || view.status === "recovered") {
      result.set(
        view.status === "needs_repair" && view.transaction_id
          ? `install/${view.transaction_id}/needs_repair`
          : `recovery/${view.profile_id}/${view.transaction_id}/${view.status}`,
        view.status === "recovered"
          ? "install.recovery.recovered"
          : "install.recovery.needs_repair",
      );
    }
  }
  const linked = new Set(
    snapshot.downloadLinks.map(([, download]) => download),
  );
  for (const row of snapshot.downloads ?? []) {
    if (row.state === "waiting_for_user") {
      result.set(
        `download/${row.id}/${row.state}`,
        "activity.download.waiting_for_user",
      );
    } else if (
      (row.state === "failed" || row.state === "completed") &&
      row.kind !== "icon" &&
      !row.parent_job_id &&
      !linked.has(row.id)
    ) {
      result.set(
        `download/${row.id}/${row.state}`,
        `activity.download.${row.state}`,
      );
    }
  }
  return result;
}

interface ActivityState {
  snapshot: ActivitySnapshot | null;
  error?: AppError;
  notice?: { message: TranslationKey; count: number };
}

export function createActivityStore(
  load = getActivitySnapshot,
  listen = listenActivityEvent,
  delay = 160,
) {
  let state: ActivityState = { snapshot: null };
  let previous: ActivitySnapshot | undefined;
  let seen = new Set<string>();
  let connected = false;
  let connecting = false;
  let reading = false;
  let generation = 0;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  let reconcile: ReturnType<typeof setInterval> | undefined;
  let cleanup: (() => void)[] = [];
  const subscribers = new Set<() => void>();
  const sequences = new Map<string, number>();

  function publish(next: ActivityState) {
    state = next;
    for (const update of subscribers) update();
  }

  function schedule(wait = delay) {
    if (timeout !== undefined || !connected || reading) return;
    timeout = setTimeout(() => {
      timeout = undefined;
      void refresh();
    }, wait);
  }

  async function refresh() {
    const started = generation;
    reading = true;
    const result = await load();
    reading = false;
    if (!connected) return;
    if (started !== generation) {
      schedule();
      return;
    }
    if (!result.ok) {
      publish({ snapshot: null, error: result.error });
      return;
    }
    const data = result.data;
    const oldRows = new Map(previous?.downloads?.map((row) => [row.id, row]));
    if (data.downloads) {
      data.downloads = data.downloads.map((row) => {
        const old = oldRows.get(row.id);
        return old && JSON.stringify(old) === JSON.stringify(row) ? old : row;
      });
    }
    const terminal = outcomes(data);
    const messages = [...terminal].filter(([key]) => !seen.has(key));
    const startupRecovery = previous
      ? []
      : (data.recovery?.profiles.filter(
          (profile) =>
            profile.status === "needs_repair" || profile.status === "recovered",
        ) ?? []);
    const notice =
      previous && messages.length > 0
        ? { message: messages[0][1], count: messages.length }
        : startupRecovery.length > 0
          ? {
              message: startupRecovery.some(
                (profile) => profile.status === "needs_repair",
              )
                ? ("install.recovery.needs_repair" as const)
                : ("install.recovery.recovered" as const),
              count: startupRecovery.length,
            }
          : state.notice;
    seen = new Set([...seen, ...terminal.keys()].slice(-1024));
    if (
      state.snapshot &&
      JSON.stringify(state.snapshot) === JSON.stringify(data)
    )
      return;
    previous = data;
    publish({ snapshot: data, notice });
  }

  function invalidate() {
    generation++;
    schedule();
  }

  async function start() {
    if (connected || connecting) return;
    connecting = true;
    const results = await Promise.allSettled(
      events.map((name) =>
        listen(name, (payload) => {
          if (
            !isRecord(payload) ||
            payload.schema_version !== 1 ||
            typeof payload.sequence !== "number" ||
            !Number.isSafeInteger(payload.sequence) ||
            payload.sequence <= (sequences.get(name) ?? 0)
          )
            return;
          sequences.set(name, payload.sequence);
          invalidate();
        }),
      ),
    );
    connecting = false;
    cleanup = results.flatMap((result) =>
      result.status === "fulfilled" ? [result.value] : [],
    );
    if (cleanup.length !== events.length || subscribers.size === 0) {
      for (const off of cleanup) off();
      cleanup = [];
      if (subscribers.size)
        publish({ snapshot: null, error: createAppError("IPC_UNAVAILABLE") });
      return;
    }
    connected = true;
    // Reconcile after missed broadcasts, history eviction, or native recovery.
    reconcile = setInterval(() => schedule(), 8_000);
    schedule(0);
  }

  return {
    snapshot: () => state,
    subscribe(update: () => void) {
      subscribers.add(update);
      void start();
      return () => {
        subscribers.delete(update);
        if (subscribers.size !== 0) return;
        connected = false;
        generation++;
        clearTimeout(timeout);
        timeout = undefined;
        clearInterval(reconcile);
        for (const off of cleanup) off();
        cleanup = [];
      };
    },
    refresh() {
      if (connected) invalidate();
      else void start();
    },
    dismiss() {
      if (state.notice) publish({ ...state, notice: undefined });
    },
  };
}

export const activityStore = createActivityStore();

export function useActivity() {
  return useSyncExternalStore(activityStore.subscribe, activityStore.snapshot);
}
