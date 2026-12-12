import { invoke } from "@tauri-apps/api/core";
import {
  createAppError,
  isRecord,
  normalizeIpcError,
  type IpcResult,
} from "./app-error";
import {
  isProfileRecoveryView,
  type InstallPhase,
  type ProfileRecoveryView,
} from "./install";
import { parseJobList, type JobList } from "./jobs";

const states = [
  "queued",
  "preparing",
  "downloading",
  "verifying",
  "staged",
  "committing",
  "completed",
  "paused",
  "waiting_for_user",
  "retry_wait",
  "cancelled",
  "failed",
  "recovering",
] as const;
const phases = [
  "preparing",
  "downloading",
  "verifying",
  "backing_up",
  "installing",
  "committing",
  "checking_recovery",
  "recovering",
  "rolling_back",
  "finalizing_commit",
  "recovered",
  "completed",
  "cancelled",
  "failed",
  "needs_repair",
] as const satisfies readonly InstallPhase[];
const transactionStates = [
  "preparing",
  "downloading",
  "verifying",
  "backing_up",
  "applying",
  "committing",
  "completed",
  "rolling_back",
  "rolled_back",
  "cancelled",
  "failed",
  "needs_repair",
] as const;
const actions = ["pause", "resume", "cancel", "retry"] as const;
export type DownloadAction = (typeof actions)[number];
export type DownloadState = (typeof states)[number];

export interface ActivityDownload {
  id: string;
  parent_job_id: string | null;
  filename: string;
  kind: string;
  source: string;
  state: DownloadState;
  progress: {
    bytes_downloaded: number;
    total_bytes: number | null;
    percent: number | null;
  };
  speed_bytes_per_sec: number | null;
  available_actions: DownloadAction[];
  failure: { code: string } | null;
  created_at: string;
  updated_at: string;
}

export interface ActivityInstall {
  transaction_id: string;
  profile_id: string;
  job_id: string | null;
  phase: InstallPhase;
  state: (typeof transactionStates)[number];
  percent: number | null;
  failure: string | null;
  cancellable: boolean;
}

export interface ActivitySnapshot {
  downloads: ActivityDownload[] | null;
  installs: ActivityInstall[];
  downloadLinks: [string, string][];
  recovery: {
    profiles: ProfileRecoveryView[];
    checking_startup: boolean;
  } | null;
  jobs: JobList;
  coordinatorJobs: (string | null)[];
}

function isId(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i.test(
      value,
    )
  );
}

function natural(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function percent(value: unknown): value is number | null {
  return value === null || (natural(value) && value <= 100);
}

function member<T extends string>(
  choices: readonly T[],
  value: unknown,
): value is T {
  return choices.some((choice) => choice === value);
}

function parseDownload(value: unknown): ActivityDownload | undefined {
  if (!isRecord(value) || !isRecord(value.progress)) return;
  const {
    id,
    parent_job_id,
    filename,
    kind,
    source,
    state,
    progress,
    speed_bytes_per_sec,
    available_actions,
    failure,
    updated_at,
    created_at,
  } = value;
  if (
    !isId(id) ||
    !(parent_job_id === null || isId(parent_job_id)) ||
    typeof filename !== "string" ||
    typeof kind !== "string" ||
    typeof source !== "string" ||
    !member(states, state) ||
    !natural(progress.bytes_downloaded) ||
    !(progress.total_bytes === null || natural(progress.total_bytes)) ||
    !percent(progress.percent) ||
    !(speed_bytes_per_sec === null || natural(speed_bytes_per_sec)) ||
    !Array.isArray(available_actions) ||
    !(
      failure === null ||
      (isRecord(failure) && typeof failure.code === "string")
    ) ||
    typeof updated_at !== "string" ||
    typeof created_at !== "string"
  )
    return;
  return {
    id,
    parent_job_id,
    filename,
    kind,
    source,
    state,
    updated_at,
    created_at,
    speed_bytes_per_sec,
    progress: {
      bytes_downloaded: progress.bytes_downloaded,
      total_bytes: progress.total_bytes,
      percent: progress.percent,
    },
    available_actions: available_actions.filter(
      (action): action is DownloadAction => member(actions, action),
    ),
    failure: failure === null ? null : { code: failure.code as string },
  };
}

function isInstall(value: unknown): value is ActivityInstall {
  return (
    isRecord(value) &&
    isId(value.transaction_id) &&
    isId(value.profile_id) &&
    (value.job_id === null || isId(value.job_id)) &&
    member(phases, value.phase) &&
    member(transactionStates, value.state) &&
    percent(value.percent) &&
    (value.failure === null || typeof value.failure === "string") &&
    typeof value.cancellable === "boolean"
  );
}

function isLink(value: unknown): value is [string, string] {
  return (
    Array.isArray(value) &&
    value.length === 2 &&
    isId(value[0]) &&
    isId(value[1])
  );
}

function parseRecovery(
  value: unknown,
): ActivitySnapshot["recovery"] | undefined {
  if (value === null) return null;
  if (
    !isRecord(value) ||
    typeof value.checking_startup !== "boolean" ||
    !Array.isArray(value.profiles) ||
    !value.profiles.every(isProfileRecoveryView)
  )
    return;
  return { checking_startup: value.checking_startup, profiles: value.profiles };
}

export function parseActivity(value: unknown): ActivitySnapshot | undefined {
  if (!isRecord(value)) return;
  const { downloads, installs, download_links, recovery, coordinator_jobs } =
    value;
  const jobs = parseJobList(value.jobs);
  if (
    !jobs ||
    !Array.isArray(installs) ||
    !installs.every(isInstall) ||
    !Array.isArray(download_links) ||
    !download_links.every(isLink) ||
    !Array.isArray(coordinator_jobs) ||
    !coordinator_jobs.every((job) => job === null || isId(job))
  )
    return;
  const recoveryView = parseRecovery(recovery);
  if (recoveryView === undefined) return;
  const queue =
    isRecord(downloads) && Array.isArray(downloads.items)
      ? downloads.items.map(parseDownload)
      : null;
  if (
    downloads !== null &&
    (!queue || !queue.every((row) => row !== undefined))
  )
    return;
  return {
    downloads: queue?.filter((row) => row !== undefined) ?? null,
    installs,
    downloadLinks: download_links,
    recovery: recoveryView,
    jobs,
    coordinatorJobs: coordinator_jobs,
  };
}

export async function getActivitySnapshot(): Promise<
  IpcResult<ActivitySnapshot>
> {
  try {
    const data = parseActivity(await invoke<unknown>("get_activity_snapshot"));
    return data
      ? { ok: true, data }
      : { ok: false, error: createAppError("UI_FAILURE") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function controlActivity(
  id: string,
  action: DownloadAction | "cancelInstall",
): Promise<IpcResult<null>> {
  try {
    if (action === "cancelInstall") {
      await invoke("cancel_activity_install", { id });
    } else {
      await invoke("control_activity_download", { id, action });
    }
    return { ok: true, data: null };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
