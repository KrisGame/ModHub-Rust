import { invoke } from "@tauri-apps/api/core";
import { expect, it, vi } from "vitest";
import {
  applyProfileMigration,
  applyProfileUpdates,
  cancelProfilePlan,
  checkProfileUpdates,
  listProfileBackups,
  planProfileUpdates,
  previewProfileMigration,
  toGlobalActivityInstallItem,
  updateBlockReasonMessageKey,
  updateStatusMessageKey,
} from "./updates";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const mockedInvoke = vi.mocked(invoke);

it("checks profile updates and maps status and block reason keys", async () => {
  mockedInvoke.mockResolvedValueOnce({
    profile_id: "p1",
    profile_revision: "rev1",
    snapshot_fingerprint: "fp",
    game_version: "1.21.1",
    loader: "fabric",
    loader_version: null,
    stale: false,
    complete: true,
    entries: [],
    summary: {
      total_entries: 0,
      available_count: 0,
      up_to_date_count: 0,
      pinned_count: 0,
      protected_count: 0,
      incompatible_count: 0,
      manual_route_count: 0,
      indeterminate_count: 0,
      unavailable_count: 0,
      unknown_count: 0,
      disabled_count: 0,
    },
    warnings: [],
  });
  const res = await checkProfileUpdates({ profile_id: "p1" });
  expect(res.ok).toBe(true);
  expect(mockedInvoke).toHaveBeenLastCalledWith("check_profile_updates", {
    request: { profile_id: "p1" },
  });
  expect(updateStatusMessageKey("indeterminate")).toBe(
    "updates.status.indeterminate",
  );
  expect(updateBlockReasonMessageKey("pinned_version")).toBe(
    "updates.block.pinned_version",
  );
});

it("plans and applies updates and migrations using expected freshness", async () => {
  const plan = {
    revision: "plan-1",
    status: "fully_resolved",
    selections: [],
    compatibility_findings: [],
    alternatives: [],
    alternative_search: { incomplete: [] },
    rejected_confirmations: [],
    actions: [],
    relationships: [],
    issues: [],
    download_estimate: { files: 1, known_bytes: "1024", unknown_sizes: 0 },
    freshness: {
      revision: "plan-1",
      profile_revision: "rev-1",
      snapshot_fingerprint: "fp-1",
    },
  };
  mockedInvoke.mockResolvedValueOnce({
    revision: "plan-1",
    profile_id: "p1",
    profile_revision: "rev-1",
    snapshot_fingerprint: "fp-1",
    can_apply: true,
    blocked_reasons: [],
    check: {
      profile_id: "p1",
      profile_revision: "rev-1",
      snapshot_fingerprint: "fp-1",
      stale: false,
      complete: true,
      warnings: [],
      entries: [],
      summary: {},
    },
    summary: {},
    plan,
  });
  const planRes = await planProfileUpdates({
    revision: "plan-1",
    profile_id: "p1",
    scope: { kind: "all_eligible" },
  });
  expect(planRes.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce({
    transaction_id: "tx-1",
    profile_id: "p1",
    job_id: null,
    source_revision: "rev-1",
    target_revision: "rev-2",
    state: "completed",
    phase: "completed",
    commit_stage: "finalized",
    progress: {
      phase: "completed",
      completed_steps: 1,
      total_steps: 1,
      bytes_processed: 1024,
      total_bytes: 1024,
      percent: 100,
      indeterminate: false,
      current_item: null,
    },
    counts: {
      install: 0,
      keep: 0,
      upgrade: 1,
      downgrade: 0,
      replace: 0,
      remove: 0,
    },
    failure: null,
    cancellable: false,
    updated_at: "2026-01-01T00:00:00Z",
  });
  const applyRes = await applyProfileUpdates({
    profile_id: "p1",
    plan_revision: "plan-1",
    expected_freshness: plan.freshness,
  });
  expect(applyRes.ok).toBe(true);
  if (applyRes.ok) {
    const activity = toGlobalActivityInstallItem(applyRes.data);
    expect(activity.phaseKey).toBe("activity.install.completed");
    expect(activity.percent).toBe(100);
  }

  mockedInvoke.mockResolvedValueOnce({
    revision: "mig-1",
    profile_id: "p1",
    profile_revision: "rev-2",
    snapshot_fingerprint: "fp-2",
    can_apply: false,
    blocked_reasons: ["manual_resolution_required"],
    environment_comparison: {
      source_game_version: "1.20.1",
      source_loader: "fabric",
      source_loader_version: null,
      target_game_version: "1.21.1",
      target_loader: "neo_forge",
      target_loader_version: null,
      game_version_changed: true,
      loader_changed: true,
      loader_version_changed: false,
      cross_loader_transition: true,
    },
    world_safety: {
      saves_preserved: true,
      config_preserved: true,
      auto_conversion_performed: false,
      backup_required: true,
      world_compatibility_guaranteed: false,
      world_count: 1,
      notice_codes: ["world_compatibility_not_guaranteed"],
    },
    items: [],
    summary: {},
    warnings: [],
    plan: {
      ...plan,
      revision: "mig-1",
      freshness: {
        revision: "mig-1",
        profile_revision: "rev-2",
        snapshot_fingerprint: "fp-2",
      },
    },
  });
  const migRes = await previewProfileMigration({
    revision: "mig-1",
    profile_id: "p1",
    target_game_version: "1.21.1",
    target_loader: "neo_forge",
  });
  expect(migRes.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce({
    transaction_id: "tx-2",
    profile_id: "p1",
    job_id: null,
    source_revision: "rev-2",
    target_revision: "rev-3",
    state: "completed",
    phase: "backing_up",
    commit_stage: "not_started",
    progress: {
      phase: "backing_up",
      completed_steps: 0,
      total_steps: 2,
      bytes_processed: 0,
      total_bytes: null,
      percent: 42,
      indeterminate: true,
      current_item: "saves",
    },
    counts: {
      install: 0,
      keep: 1,
      upgrade: 0,
      downgrade: 0,
      replace: 0,
      remove: 0,
    },
    failure: null,
    cancellable: true,
    updated_at: "2026-01-01T00:00:00Z",
  });
  const applyMigRes = await applyProfileMigration({
    profile_id: "p1",
    plan_revision: "mig-1",
    expected_freshness: plan.freshness,
  });
  expect(applyMigRes.ok).toBe(true);
  if (applyMigRes.ok) {
    // Never expose a fake percentage when total_bytes is null
    const activity = toGlobalActivityInstallItem(applyMigRes.data);
    expect(activity.indeterminate).toBe(true);
    expect(activity.percent).toBeNull();
  }

  mockedInvoke.mockResolvedValueOnce(undefined);
  expect((await cancelProfilePlan("mig-1")).ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce([
    {
      backup_id: "b1",
      transaction_id: "tx-2",
      profile_id: "p1",
      profile_revision: "rev-2",
      reason: "profile_migration",
      source_game_version: "1.20.1",
      source_loader: "fabric",
      source_loader_version: null,
      target_game_version: "1.21.1",
      target_loader: "neo_forge",
      target_loader_version: null,
      file_count: 3,
      total_bytes: 512,
      world_compatibility_guaranteed: false,
      created_at: "2026-01-01T00:00:00Z",
    },
  ]);
  const backups = await listProfileBackups("p1");
  expect(backups.ok).toBe(true);
});

it("rejects malformed backup responses", async () => {
  mockedInvoke.mockResolvedValueOnce([{ bad: true }]);
  const res = await listProfileBackups("p1");
  expect(res.ok).toBe(false);
});

it("rejects late profile and malformed snapshot responses", async () => {
  const report = {
    profile_id: "wrong",
    profile_revision: "r",
    snapshot_fingerprint: "fp",
    complete: true,
    stale: false,
    summary: {},
    warnings: [],
    entries: [],
  };
  mockedInvoke.mockResolvedValueOnce(report);
  expect((await checkProfileUpdates({ profile_id: "p" })).ok).toBe(false);
  mockedInvoke.mockResolvedValueOnce({
    ...report,
    profile_id: "p",
    entries: [{ status: "future" }],
  });
  expect((await checkProfileUpdates({ profile_id: "p" })).ok).toBe(false);
  mockedInvoke.mockResolvedValueOnce({
    profile_id: "p",
    revision: "r",
    plan: {},
    summary: {},
    check: report,
    can_apply: true,
  });
  expect(
    (
      await planProfileUpdates({
        profile_id: "p",
        revision: "r",
        scope: { kind: "all_eligible" },
      })
    ).ok,
  ).toBe(false);
});
