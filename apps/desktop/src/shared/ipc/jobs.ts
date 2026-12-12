import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { UnlistenFn } from "@tauri-apps/api/event";
import {
  createAppError,
  isRecord,
  normalizeIpcError,
  parseNativeAppError,
} from "./app-error";
import type { AppError, IpcResult } from "./app-error";

export type JobId = string;
export type JobProgress =
  { kind: "indeterminate" } | { kind: "determinate"; percent: number };
type JobState =
  | { status: "running" | "cancelling" | "succeeded" | "cancelled" }
  | { status: "failed"; error: AppError };

export interface JobSnapshot {
  id: JobId;
  state: JobState;
  progress: JobProgress;
  started_at: number;
  updated_at: number;
}

export interface JobList {
  sequence: number;
  jobs: JobSnapshot[];
}

export interface JobChanged {
  schema_version: 1;
  sequence: number;
  timestamp: number;
  entity_id: JobId;
  job: JobSnapshot;
  evicted_id: JobId | null;
}

export type CancelResult =
  "requested" | "already_requested" | "already_finished";

function isJobId(value: unknown): value is JobId {
  return (
    typeof value === "string" &&
    /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(
      value,
    )
  );
}

function isNatural(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function parseState(value: unknown): JobState | undefined {
  if (!isRecord(value)) return;
  const { status } = value;
  if (
    status === "running" ||
    status === "cancelling" ||
    status === "succeeded" ||
    status === "cancelled"
  ) {
    return { status };
  }
  if (status === "failed") {
    const error = parseNativeAppError(value.error);
    if (error) return { status, error };
  }
}

function parseProgress(value: unknown): JobProgress | undefined {
  if (!isRecord(value)) return;
  const { kind, percent } = value;
  if (kind === "indeterminate") return { kind };
  if (kind === "determinate" && isNatural(percent) && percent <= 100)
    return { kind, percent };
}

function parseSnapshot(value: unknown): JobSnapshot | undefined {
  if (!isRecord(value)) return;
  const { id, started_at, updated_at } = value;
  const state = parseState(value.state);
  const progress = parseProgress(value.progress);
  if (
    isJobId(id) &&
    isNatural(started_at) &&
    isNatural(updated_at) &&
    state &&
    progress
  ) {
    return { id, state, progress, started_at, updated_at };
  }
}

async function request<T>(
  command: string,
  parse: (value: unknown) => T | undefined,
  args?: { jobId: JobId },
): Promise<IpcResult<T>> {
  try {
    const data = parse(await invoke<unknown>(command, args));
    if (data !== undefined) return { ok: true, data };
    return { ok: false, error: createAppError("INVALID_JOB_RESPONSE") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export function parseJobList(value: unknown): JobList | undefined {
  if (
    !isRecord(value) ||
    !isNatural(value.sequence) ||
    !Array.isArray(value.jobs) ||
    value.jobs.length > 66
  )
    return;
  const jobs = value.jobs.map(parseSnapshot);
  if (jobs.every((job) => job !== undefined))
    return { sequence: value.sequence, jobs };
}

export function listJobs(): Promise<IpcResult<JobList>> {
  return request("list_jobs", parseJobList);
}

export function getJob(jobId: JobId): Promise<IpcResult<JobSnapshot>> {
  return request(
    "get_job",
    (value) => {
      const job = parseSnapshot(value);
      if (job?.id === jobId) return job;
    },
    { jobId },
  );
}

export function cancelJob(jobId: JobId): Promise<IpcResult<CancelResult>> {
  return request(
    "cancel_job",
    (value) => {
      if (
        value === "requested" ||
        value === "already_requested" ||
        value === "already_finished"
      )
        return value;
    },
    { jobId },
  );
}

export async function listenForJobChanges(
  onChange: (event: IpcResult<JobChanged>) => void,
): Promise<IpcResult<UnlistenFn>> {
  try {
    const unlisten = await listen<unknown>(
      "job:changed",
      ({ payload }) => {
        if (isRecord(payload)) {
          const { schema_version, sequence, timestamp, entity_id, evicted_id } =
            payload;
          const job = parseSnapshot(payload.job);
          if (
            schema_version === 1 &&
            isNatural(sequence) &&
            sequence > 0 &&
            isNatural(timestamp) &&
            job &&
            entity_id === job.id &&
            (evicted_id === null ||
              (isJobId(evicted_id) && evicted_id !== entity_id))
          ) {
            onChange({
              ok: true,
              data: {
                schema_version,
                sequence,
                timestamp,
                entity_id,
                job,
                evicted_id,
              },
            });
            return;
          }
        }
        onChange({ ok: false, error: createAppError("INVALID_JOB_RESPONSE") });
      },
      { target: { kind: "WebviewWindow", label: "main" } },
    );
    return { ok: true, data: unlisten };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
