import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, expect, it, vi } from "vitest";
import { cancelJob, getJob, listJobs, listenForJobChanges } from "./jobs";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
beforeEach(() => vi.resetAllMocks());

const id = "21ca8699-0123-4f82-8270-e291de841df1";
const job = {
  id,
  state: { status: "running" },
  progress: { kind: "determinate", percent: 45 },
  started_at: 20,
  updated_at: 31,
};

it("reads bounded snapshots and sends the typed cancellation request", async () => {
  const list = { sequence: 2, jobs: [job] };
  vi.mocked(invoke)
    .mockResolvedValueOnce(list)
    .mockResolvedValueOnce(job)
    .mockResolvedValueOnce("requested");
  await expect(listJobs()).resolves.toEqual({ ok: true, data: list });
  await expect(getJob(id)).resolves.toEqual({ ok: true, data: job });
  await expect(cancelJob(id)).resolves.toEqual({ ok: true, data: "requested" });
  expect(invoke).toHaveBeenNthCalledWith(3, "cancel_job", { jobId: id });
});

it("rejects out-of-range progress and redacts unsafe errors", async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce({
      ...job,
      progress: { kind: "determinate", percent: 101 },
    })
    .mockRejectedValueOnce({
      code: "JOB_NOT_FOUND",
      message_key: "error.job_not_found",
      retryable: false,
      correlation_id: "ipc-1",
      params: { detail: "opaque-test-value" },
    });
  await expect(getJob(id)).resolves.toMatchObject({
    ok: false,
    error: { code: "INVALID_JOB_RESPONSE" },
  });
  await expect(cancelJob(id)).resolves.toMatchObject({
    ok: false,
    error: { code: "IPC_UNAVAILABLE" },
  });
});

it("validates the version and entity ID of events and returns the unsubscriber", async () => {
  const unlisten = vi.fn();
  const event = {
    schema_version: 1,
    sequence: 2,
    timestamp: 31,
    entity_id: id,
    job,
    evicted_id: null,
  };
  vi.mocked(listen).mockImplementation(async (name, handler, options) => {
    expect(name).toBe("job:changed");
    expect(options).toEqual({
      target: { kind: "WebviewWindow", label: "main" },
    });
    for (const payload of [
      event,
      { ...event, schema_version: 2 },
      { ...event, entity_id: "wrong" },
    ]) {
      handler({ event: name, id: 1, payload });
    }
    return unlisten;
  });
  const onChange = vi.fn();
  await expect(listenForJobChanges(onChange)).resolves.toEqual({
    ok: true,
    data: unlisten,
  });
  expect(onChange).toHaveBeenNthCalledWith(1, { ok: true, data: event });
  expect(
    onChange.mock.calls.slice(1).map(([result]) => result.error.code),
  ).toEqual(["INVALID_JOB_RESPONSE", "INVALID_JOB_RESPONSE"]);
});
