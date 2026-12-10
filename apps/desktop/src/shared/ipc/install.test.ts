import { expect, it } from "vitest";
import { en, ru } from "../i18n/messages";
import {
  isProfileRecoveryView,
  profileLockReasonMessageKey,
  recoveryStatusMessageKey,
  toGlobalActivityRecoveryItems,
  toProfileCardRecoveryState,
} from "./install";
import type {
  ProfileLockReasonCode,
  ProfileRecoveryStatus,
  ProfileRecoveryView,
  RecoveryActivitySnapshot,
} from "./install";

function makeRecoveryView(
  overrides: Partial<ProfileRecoveryView> = {},
): ProfileRecoveryView {
  return {
    profile_id: "11111111-1111-4111-8111-111111111111",
    transaction_id: "22222222-2222-4222-8222-222222222222",
    status: "recovering",
    phase: "recovering",
    profile_state: "installing",
    commit_stage: "not_started",
    outcome: null,
    lock_reason: { reason: "recovering" },
    progress: {
      phase: "recovering",
      completed_steps: 1,
      total_steps: 3,
      bytes_processed: 0,
      total_bytes: null,
      percent: null,
      indeterminate: true,
      current_item: null,
    },
    diagnostics: [],
    failure: null,
    updated_at: "2026-12-10T00:00:00.000Z",
    ...overrides,
  };
}

it("maps all recovery statuses and lock reasons to EN/RU keys without fake percents", () => {
  const statuses: ProfileRecoveryStatus[] = [
    "checking_incomplete",
    "recovering",
    "rolling_back",
    "finalizing_commit",
    "recovered",
    "needs_repair",
  ];
  for (const status of statuses) {
    const key = recoveryStatusMessageKey(status);
    expect(en[key]).toBeTruthy();
    expect(ru[key]).toBeTruthy();
  }

  const reasons: ProfileLockReasonCode[] = [
    "checking_recovery",
    "recovering",
    "rolling_back",
    "finalizing_commit",
    "installing",
    "running",
    "deleting",
    "needs_repair",
    "busy",
  ];
  for (const reason of reasons) {
    const key = profileLockReasonMessageKey({ reason });
    expect(key).not.toBeNull();
    if (key) {
      expect(en[key]).toBeTruthy();
      expect(ru[key]).toBeTruthy();
    }
  }
});

it("projects profile card and global activity states cleanly", () => {
  const unknownBytesView = makeRecoveryView({
    progress: {
      phase: "rolling_back",
      completed_steps: 1,
      total_steps: 2,
      bytes_processed: 0,
      total_bytes: null,
      percent: 50,
      indeterminate: true,
      current_item: null,
    },
    status: "rolling_back",
    phase: "rolling_back",
    lock_reason: { reason: "rolling_back" },
  });
  expect(isProfileRecoveryView(unknownBytesView)).toBe(true);

  const card = toProfileCardRecoveryState(unknownBytesView);
  expect(card.isLocked).toBe(true);
  expect(card.requiresRepair).toBe(false);
  expect(card.indeterminate).toBe(true);
  expect(card.percent).toBeNull();
  expect(card.statusKey).toBe("install.recovery.rolling_back");
  expect(card.lockReasonKey).toBe("install.lock.rolling_back");

  const needsRepairView = makeRecoveryView({
    status: "needs_repair",
    phase: "needs_repair",
    profile_state: "needs_repair",
    lock_reason: { reason: "needs_repair" },
    diagnostics: ["corrupted_file_backup", "external_file_modification"],
  });
  const snapshot: RecoveryActivitySnapshot = {
    checking_startup: false,
    summary: {
      checking_count: 0,
      recovering_count: 0,
      rolling_back_count: 1,
      finalizing_commit_count: 0,
      recovered_count: 0,
      needs_repair_count: 1,
    },
    profiles: [unknownBytesView, needsRepairView],
    updated_at: "2026-12-10T00:00:00.000Z",
  };
  const items = toGlobalActivityRecoveryItems(snapshot);
  expect(items).toHaveLength(2);
  expect(items[1]?.statusKey).toBe("install.recovery.needs_repair");
  expect(items[1]?.lockReasonKey).toBe("install.lock.needs_repair");
});
