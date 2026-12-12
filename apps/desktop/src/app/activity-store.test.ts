import { afterEach, expect, it, vi } from "vitest";
import {
  activityModel,
  createActivityStore,
  downloadGroup,
} from "./activity-store";
import { parseActivity, type ActivitySnapshot } from "../shared/ipc/activity";
import type { IpcResult } from "../shared/ipc/app-error";

const id = "918247db-d091-4701-844f-87fd4f206fe4";
const row = {
  id,
  parent_job_id: null,
  filename: "fixture.zip",
  kind: "resource_pack",
  source: "modrinth",
  state: "downloading",
  progress: { bytes_downloaded: 32, total_bytes: null, percent: null },
  speed_bytes_per_sec: null,
  available_actions: ["pause", "cancel", "remove_from_history"],
  failure: null,
  created_at: "2026-12-13T00:00:00Z",
  updated_at: "2026-12-13T00:00:01Z",
};

function snapshot(items: unknown[] = []) {
  return {
    downloads: { items },
    jobs: { sequence: 0, jobs: [] },
    installs: [],
    download_links: [],
    recovery: null,
    coordinator_jobs: [null, null],
  };
}

function result(
  data: unknown = snapshot(),
): Extract<IpcResult<ActivitySnapshot>, { ok: true }> {
  const parsed = parseActivity(data);
  if (!parsed) throw new Error("Invalid fixture");
  return { ok: true, data: parsed };
}

afterEach(() => vi.useRealTimers());

it("keeps indeterminate progress and shows localized groups across queue states", () => {
  const parsed = parseActivity(snapshot([row]));
  expect(parsed?.downloads?.[0]).toMatchObject({
    progress: { bytes_downloaded: 32, total_bytes: null, percent: null },
    available_actions: ["pause", "cancel"],
  });
  expect(
    parseActivity(snapshot([{ ...row, state: "invalid" }])),
  ).toBeUndefined();
  for (const [state, group] of Object.entries({
    queued: "waiting",
    downloading: "active",
    paused: "paused",
    failed: "attention",
    completed: "recent",
  })) {
    const data = result(snapshot([{ ...row, state }])).data;
    expect(downloadGroup(data.downloads![0])).toBe(group);
    expect(activityModel(data).byGroup).toMatchObject({ [group]: 1 });
  }
});

it("announces repair once even when both recovery and the install report the same outcome", async () => {
  vi.useFakeTimers();
  const profile = "a5897b3b-b940-499f-902b-7ab3ac4a6ce0";
  const repair = {
    profile_id: profile,
    transaction_id: id,
    status: "needs_repair",
    phase: "needs_repair",
    profile_state: "needs_repair",
    lock_reason: { reason: "needs_repair" },
    diagnostics: ["journal_corrupted"],
    progress: { indeterminate: true, percent: null, total_bytes: null },
    updated_at: row.updated_at,
  };
  const installed = {
    transaction_id: id,
    profile_id: profile,
    job_id: null,
    phase: "needs_repair",
    state: "needs_repair",
    percent: null,
    failure: "PROFILE_NEEDS_REPAIR",
    cancellable: false,
  };
  const terminal = () =>
    result({
      ...snapshot(),
      installs: [installed],
      recovery: { profiles: [repair], checking_startup: false },
    });
  const load = vi.fn(async () => terminal()).mockResolvedValueOnce(result());
  const store = createActivityStore(load, async () => () => undefined, 5);
  const dispose = store.subscribe(vi.fn());
  await vi.advanceTimersByTimeAsync(1);
  expect(store.snapshot().notice).toBeUndefined();
  store.refresh();
  await vi.advanceTimersByTimeAsync(6);
  expect(store.snapshot().notice).toEqual({
    message: "install.recovery.needs_repair",
    count: 1,
  });
  store.dismiss();
  store.refresh();
  await vi.advanceTimersByTimeAsync(6);
  expect(store.snapshot().notice).toBeUndefined();
  dispose();

  const atStartup = createActivityStore(
    async () => terminal(),
    async () => () => undefined,
    5,
  );
  const closeStartup = atStartup.subscribe(vi.fn());
  await vi.advanceTimersByTimeAsync(1);
  expect(atStartup.snapshot().notice).toEqual({
    message: "install.recovery.needs_repair",
    count: 1,
  });
  closeStartup();
});

it("registers listeners first and replaces conflicting, late and evicted state", async () => {
  vi.useFakeTimers();
  const receivers = new Map<string, (payload: unknown) => void>();
  const unlisten = vi.fn();
  const listen = vi.fn(
    async (name: string, receive: (payload: unknown) => void) => {
      receivers.set(name, receive);
      return unlisten;
    },
  );
  let release!: (data: ReturnType<typeof result>) => void;
  const load = vi
    .fn(async () => result())
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    )
    .mockResolvedValueOnce(result(snapshot([{ ...row, state: "paused" }])));
  const store = createActivityStore(load, listen, 10);
  const off = store.subscribe(vi.fn());
  const another = store.subscribe(vi.fn());
  expect(listen).toHaveBeenCalledTimes(4);
  expect(load).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  const event = (sequence: number, name = "download:changed") =>
    receivers.get(name)?.({ schema_version: 1, sequence });
  event(2);
  release(result(snapshot([row])));
  await vi.advanceTimersByTimeAsync(11);
  expect(store.snapshot().snapshot?.downloads?.[0].state).toBe("paused");
  event(2);
  event(1);
  await vi.advanceTimersByTimeAsync(12);
  expect(load).toHaveBeenCalledTimes(2);
  event(1, "install:recovery_changed");
  event(1, "install:changed");
  await vi.advanceTimersByTimeAsync(12);
  expect(load).toHaveBeenCalledTimes(3);
  expect(store.snapshot().snapshot?.downloads).toEqual([]);
  another();
  expect(unlisten).not.toHaveBeenCalled();
  off();
  expect(unlisten).toHaveBeenCalledTimes(4);
});
