import {
  belongsTo,
  committed,
  executable,
  sameSelection,
} from "./profiles/useProfileChanges";
import { filterChanges } from "./profiles/ChangeFiles";
import { expect, it } from "vitest";
import {
  applyUpdateCheckReport,
  buildApplyRequest,
  buildGlobalActivityPanelState,
  buildMigrationContextDetails,
  buildMigrationPreviewRequest,
  buildUpdateContextDetails,
  buildUpdatePlanRequest,
  clearUpdateSelection,
  countStatuses,
  createMigrationPreviewState,
  createUpdateListState,
  ignoreUpdateCandidate,
  selectAllEligibleUpdates,
  setMigrationEntryDecision,
  setMigrationTargetEnvironment,
  toMigrationChangeSummaryView,
  toggleUpdateSelection,
  toUpdateBlockReasonView,
  toUpdateChangeSummaryView,
  toVersionComparisonView,
} from "./profile-updates";
import type {
  ProfileMigrationPreviewDto,
  ProfileUpdateCheckReport,
  UpdateCheckEntry,
  UpdatePlanPreviewDto,
} from "../shared/ipc/updates";

function makeEntry(overrides: Partial<UpdateCheckEntry>): UpdateCheckEntry {
  return {
    entry_key: "managed:1",
    title: "Sodium",
    filename: "sodium-1.0.0.jar",
    content_kind: "mod",
    enabled: true,
    origin: "managed",
    pin: "none",
    locally_modified: false,
    explicit: true,
    current_project: { source: "modrinth", id: "sodium" },
    current_version: { source: "modrinth", id: "v1" },
    current_file: {
      version: { source: "modrinth", id: "v1" },
      external_file: "sodium-1.0.0.jar",
    },
    current_version_number: "1.0.0",
    protection: "none",
    status: "update_available",
    block_reason: null,
    auto_selectable: true,
    selected_by_default: true,
    candidate: {
      installed_version: "1.0.0",
      installed_filename: "sodium-1.0.0.jar",
      candidate_version: "1.1.0",
      candidate_filename: "sodium-1.1.0.jar",
      candidate_project: { source: "modrinth", id: "sodium" },
      candidate_version_id: { source: "modrinth", id: "v2" },
      candidate_file_id: {
        version: { source: "modrinth", id: "v2" },
        external_file: "sodium-1.1.0.jar",
      },
      version_order: "upgrade",
      channel: "release",
      source: "modrinth",
      size_bytes: 2048,
      official_url: "https://modrinth.com/mod/sodium",
    },
    manual_route: null,
    compatibility_notes: [],
    ...overrides,
  };
}

it("manages update selection, ignore, diff, block reasons, and context details", () => {
  const e1 = makeEntry({});
  const e2 = makeEntry({
    entry_key: "managed:2",
    title: "PinnedMod",
    pin: "version",
    protection: "pinned_version",
    status: "pinned",
    block_reason: "pinned_version",
    auto_selectable: false,
    selected_by_default: false,
  });
  const report: ProfileUpdateCheckReport = {
    profile_id: "p1",
    profile_revision: "rev1",
    snapshot_fingerprint: "fp1",
    game_version: "1.21.1",
    loader: "fabric",
    loader_version: null,
    stale: false,
    complete: true,
    entries: [e1, e2],
    summary: {
      total_entries: 2,
      available_count: 1,
      up_to_date_count: 0,
      pinned_count: 1,
      protected_count: 1,
      incompatible_count: 0,
      manual_route_count: 0,
      indeterminate_count: 0,
      unavailable_count: 0,
      unknown_count: 0,
      disabled_count: 0,
    },
    warnings: [],
  };

  let state = createUpdateListState("p1");
  state = applyUpdateCheckReport(state, report);
  expect(state.selectedKeys).toEqual(["managed:1"]);
  expect(countStatuses(report.entries).pinned).toBe(1);

  const reqSingle = buildUpdatePlanRequest(state);
  expect(reqSingle.scope).toEqual({ kind: "single", entry_key: "managed:1" });

  state = toggleUpdateSelection(state, "managed:2");
  expect(state.selectedKeys).toEqual(["managed:1", "managed:2"]);
  const reqMulti = buildUpdatePlanRequest(state);
  expect(reqMulti.scope).toEqual({
    kind: "selected",
    entry_keys: ["managed:1", "managed:2"],
  });

  state = clearUpdateSelection(state);
  expect(state.selectedKeys).toEqual([]);
  state = selectAllEligibleUpdates(state);
  expect(state.selectedKeys).toEqual(["managed:1"]);

  state = ignoreUpdateCandidate(state, "managed:1");
  expect(state.selectedKeys).toEqual([]);
  expect(state.ignoredVersions).toHaveLength(1);

  const diff = toVersionComparisonView(e1);
  expect(diff.installedVersion).toBe("1.0.0");
  expect(diff.candidateVersion).toBe("1.1.0");

  const block = toUpdateBlockReasonView(e2);
  expect(block.reasonKey).toBe("updates.block.pinned_version");
  expect(block.autoSelectable).toBe(false);

  const fakePlanPreview = {
    revision: "plan-1",
    profile_id: "p1",
    profile_revision: "rev1",
    snapshot_fingerprint: "fp1",
    can_apply: true,
    blocked_reasons: [],
    check: report,
    summary: {
      upgrades_count: 1,
      replacements_count: 0,
      new_dependencies_count: 0,
      changed_dependencies_count: 0,
      kept_count: 1,
      conflict_count: 0,
      confirmation_required_count: 0,
      manual_route_count: 0,
      unavailable_count: 0,
    },
    plan: {
      profile_snapshot: { complete: true, stale: false },
      revision: "plan-1",
      status: "fully_resolved",
      environment: {
        game_version: "1.21.1",
        loader: "fabric",
        loader_version: null,
        java_version: null,
        side: "client",
      },
      datapack_world: null,
      datapack_world_required: false,
      selections: [],
      policy: state.policy,
      download_estimate: { files: 1, known_bytes: "2048", unknown_sizes: 0 },
      freshness: {
        revision: "plan-1",
        profile_revision: "rev1",
        snapshot_fingerprint: "fp1",
      },
      reverse_coverage: "complete",
      compatibility_state: "compatible_metadata",
      compatibility_findings: [],
      actions: [],
      relationships: [],
      issues: [],
      alternatives: [],
      alternative_search: { checked: 0, incomplete: [] },
      orphan_suggestions: [],
      rejected_confirmations: [],
    },
  } as unknown as UpdatePlanPreviewDto;

  const profile = { id: "p1", revision: "rev1" };
  expect(belongsTo(fakePlanPreview, profile, "plan-1")).toBe(true);
  expect(
    belongsTo(fakePlanPreview, { ...profile, id: "another" }, "plan-1"),
  ).toBe(false);
  expect(
    belongsTo(fakePlanPreview, { ...profile, revision: "rev2" }, "plan-1"),
  ).toBe(false);
  expect(belongsTo(fakePlanPreview, profile, "obsolete")).toBe(false);
  expect(executable(fakePlanPreview)).toBe(true);
  expect(executable({ ...fakePlanPreview, can_apply: false })).toBe(false);
  expect(
    executable({ ...fakePlanPreview, check: { ...report, stale: true } }),
  ).toBe(false);
  expect(
    executable({
      ...fakePlanPreview,
      blocked_reasons: ["dependency_conflict"],
    }),
  ).toBe(false);
  expect(
    executable({
      ...fakePlanPreview,
      plan: { ...fakePlanPreview.plan, status: "blocked" },
    }),
  ).toBe(false);
  expect(
    executable({
      ...fakePlanPreview,
      plan: {
        ...fakePlanPreview.plan,
        rejected_confirmations: [
          {
            token: {
              ...fakePlanPreview.plan.freshness,
              action_fingerprint: "old",
            },
            reason: "obsolete",
          },
        ],
      },
    }),
  ).toBe(false);
  const selected = selectAllEligibleUpdates(state);
  expect(sameSelection(selected, fakePlanPreview)).toBe(true);
  expect(
    sameSelection(selected, {
      ...fakePlanPreview,
      check: { ...report, entries: [e2] },
    }),
  ).toBe(false);
  expect(
    sameSelection(selected, {
      ...fakePlanPreview,
      check: {
        ...report,
        entries: [
          makeEntry({
            candidate: {
              ...e1.candidate!,
              candidate_version_id: { source: "modrinth", id: "v3" },
            },
          }),
        ],
      },
    }),
  ).toBe(false);
  const tx = {
    profile_id: "p1",
    source_revision: "rev1",
    state: "completed",
    phase: "completed",
    commit_stage: "finalized",
  } as const;
  expect(committed(tx, fakePlanPreview)).toBe(true);
  for (const phase of [
    "cancelled",
    "failed",
    "rolling_back",
    "needs_repair",
    "backing_up",
  ] as const)
    expect(committed({ ...tx, phase }, fakePlanPreview)).toBe(false);
  expect(
    committed({ ...tx, commit_stage: "sqlite_committed" }, fakePlanPreview),
  ).toBe(false);
  const summaryView = toUpdateChangeSummaryView(fakePlanPreview);
  expect(summaryView.canApply).toBe(true);
  const details = buildUpdateContextDetails(e1, fakePlanPreview);
  expect(details.versionDiff?.candidateFilename).toBe("sodium-1.1.0.jar");
  expect(buildApplyRequest(fakePlanPreview).plan_revision).toBe("plan-1");
});

it("manages migration preview state, decisions, world safety, and global activity", () => {
  let mig = createMigrationPreviewState("p1", "1.21.1", "neo_forge");
  mig = setMigrationEntryDecision(mig, "managed:1", { kind: "disable" });
  const req = buildMigrationPreviewRequest(mig);
  expect(req.target_game_version).toBe("1.21.1");
  expect(req.decisions).toEqual([
    { entry_key: "managed:1", decision: { kind: "disable" } },
  ]);

  mig = setMigrationTargetEnvironment(mig, "1.21.4", "fabric", "0.16.0");
  expect(mig.decisions).toEqual({});

  const fakeMigPreview = {
    revision: "mig-1",
    profile_id: "p1",
    profile_revision: "rev1",
    snapshot_fingerprint: "fp1",
    environment_comparison: {
      source_game_version: "1.20.1",
      source_loader: "fabric",
      source_loader_version: null,
      target_game_version: "1.21.4",
      target_loader: "fabric",
      target_loader_version: "0.16.0",
      game_version_changed: true,
      loader_changed: false,
      loader_version_changed: true,
      cross_loader_transition: false,
    },
    world_safety: {
      saves_preserved: true,
      config_preserved: true,
      auto_conversion_performed: false,
      backup_required: true,
      world_compatibility_guaranteed: false,
      world_count: 2,
      notice_codes: ["saves_preserved_unmodified"],
    },
    items: [
      {
        entry_key: "managed:1",
        title: "Sodium",
        filename: "sodium.jar",
        content_kind: "mod",
        origin: "managed",
        pin: "none",
        locally_modified: false,
        status: "manual_resolution",
        reason_codes: ["no_compatible_version_for_target"],
        current_version_number: "1.0.0",
        target_project: null,
        target_version: null,
        target_file: null,
        target_version_number: null,
        target_filename: null,
        target_source: null,
        available_decisions: ["auto", "keep", "disable", "remove"],
        chosen_decision: "auto",
        manual_route: null,
        confirmation_required: false,
      },
    ],
    summary: {
      total_entries: 1,
      keep_count: 0,
      upgrade_count: 0,
      downgrade_count: 0,
      replace_count: 0,
      alternative_count: 0,
      disable_count: 0,
      remove_count: 0,
      manual_resolution_count: 1,
      manual_route_count: 0,
      disabled_preserved_count: 0,
      missing_count: 0,
      new_dependencies_count: 0,
      changed_dependencies_count: 0,
      conflict_count: 0,
      confirmation_required_count: 0,
    },
    warnings: [],
    can_apply: false,
    blocked_reasons: ["manual_resolution_required"],
    plan: {
      revision: "mig-1",
      download_estimate: { files: 0, known_bytes: "0", unknown_sizes: 0 },
      freshness: {
        revision: "mig-1",
        profile_revision: "rev1",
        snapshot_fingerprint: "fp1",
      },
      actions: [],
      issues: [],
      alternatives: [],
    },
  } as unknown as ProfileMigrationPreviewDto;

  const summary = toMigrationChangeSummaryView(fakeMigPreview);
  expect(summary.worldSafety?.world_compatibility_guaranteed).toBe(false);
  const ctx = buildMigrationContextDetails(
    fakeMigPreview.items[0],
    fakeMigPreview,
  );
  expect(ctx.statusKey).toBe("migration.status.manual_resolution");

  const globalActivity = buildGlobalActivityPanelState(
    [
      {
        transactionId: "tx-1",
        profileId: "p1",
        phase: "backing_up",
        phaseKey: "activity.install.backing_up",
        indeterminate: true,
        percent: null,
        currentItem: "saves",
        cancellable: true,
      },
    ],
    [],
  );
  expect(globalActivity.hasActiveWork).toBe(true);
});

it("filters versions, filenames and unknown states without changing the original selection order", () => {
  const files = [
    makeEntry({ title: "Mod 10", status: "indeterminate" }),
    makeEntry({ title: "Mod 2", status: "metadata_unavailable" }),
  ];
  expect(
    filterChanges(files, "SODIUM-1.1", "metadata_unavailable", "name", "en"),
  ).toEqual([files[1]]);
  expect(filterChanges(files, "", "indeterminate", "name", "ru")).toEqual([
    files[0],
  ]);
  expect(filterChanges(files, "", "", "name", "en")).toEqual([
    files[1],
    files[0],
  ]);
  expect(filterChanges(files, "absent", "", "name", "ru")).toEqual([]);
});

it("resets prior migration decisions and confirmations on target or file changes", () => {
  const state = {
    ...createMigrationPreviewState("p", "1.21.1", "fabric"),
    confirmations: [
      {
        revision: "r",
        profile_revision: "p",
        snapshot_fingerprint: "fp",
        action_fingerprint: "a",
      },
    ],
  };
  const changed = setMigrationEntryDecision(state, "mod", { kind: "remove" });
  expect(changed.confirmations).toEqual([]);
  const vanilla = setMigrationTargetEnvironment(
    { ...changed, confirmations: state.confirmations },
    "1.21.2",
    "vanilla",
  );
  expect(buildMigrationPreviewRequest(vanilla)).toMatchObject({
    decisions: [],
    confirmations: [],
    target_loader: "vanilla",
    target_loader_version: null,
  });
});

it("never includes protected, unavailable or indeterminate items in a group", () => {
  const entries = (
    [
      "pinned",
      "manual_file",
      "locally_modified",
      "indeterminate",
      "untracked",
      "unknown_origin",
      "manual_route",
      "metadata_unavailable",
      "disabled",
      "up_to_date",
      "incompatible",
    ] as const
  ).map((status) =>
    makeEntry({ entry_key: status, status, auto_selectable: false }),
  );
  const state = applyUpdateCheckReport(createUpdateListState("profile"), {
    entries,
  } as ProfileUpdateCheckReport);
  expect(selectAllEligibleUpdates(state).selectedKeys).toEqual([]);
  expect(countStatuses(entries).up_to_date).toBe(1);
  const ready = applyUpdateCheckReport(state, {
    entries: [
      ...entries,
      makeEntry({ entry_key: "a" }),
      makeEntry({ entry_key: "b" }),
    ],
  } as ProfileUpdateCheckReport);
  expect(buildUpdatePlanRequest(selectAllEligibleUpdates(ready)).scope).toEqual(
    { kind: "selected", entry_keys: ["a", "b"] },
  );
});
