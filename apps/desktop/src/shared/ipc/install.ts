import type { TranslationKey } from "../i18n/messages";
import { isRecord } from "./app-error";
import type { ProfileState } from "./profiles";

export const INSTALL_CHANGED_EVENT = "install:changed";
export const RECOVERY_CHANGED_EVENT = "install:recovery_changed";

export type InstallPhase =
  | "preparing"
  | "downloading"
  | "verifying"
  | "backing_up"
  | "installing"
  | "committing"
  | "checking_recovery"
  | "recovering"
  | "rolling_back"
  | "finalizing_commit"
  | "recovered"
  | "completed"
  | "cancelled"
  | "failed"
  | "needs_repair";

export type CommitStage =
  | "not_started"
  | "fs_applied"
  | "lockfile_committed"
  | "sqlite_committed"
  | "finalized";

export type ProfileRecoveryStatus =
  | "checking_incomplete"
  | "recovering"
  | "rolling_back"
  | "finalizing_commit"
  | "recovered"
  | "needs_repair";

export type RecoveryOutcomeKind =
  | "no_action_needed"
  | "rolled_back"
  | "rolled_forward"
  | "cleaned_orphan_artifacts"
  | "needs_repair";

export type RecoveryDiagnosticCode =
  | "journal_corrupted"
  | "unsupported_journal_version"
  | "missing_profile_directory"
  | "unsafe_filesystem_redirect"
  | "corrupted_lockfile"
  | "lockfile_revision_mismatch"
  | "corrupted_lockfile_backup"
  | "missing_lockfile_backup"
  | "corrupted_file_backup"
  | "missing_file_backup"
  | "external_file_modification"
  | "target_file_hash_mismatch"
  | "unexpected_target_file"
  | "ambiguous_commit_state"
  | "orphan_installing_state"
  | "insufficient_disk_space"
  | "storage_failure";

export type ProfileLockReasonCode =
  | "checking_recovery"
  | "recovering"
  | "rolling_back"
  | "finalizing_commit"
  | "installing"
  | "running"
  | "deleting"
  | "needs_repair"
  | "busy";

export interface ProfileLockReason {
  reason: ProfileLockReasonCode;
}

export interface InstallProgress {
  phase: InstallPhase;
  completed_steps: number;
  total_steps: number;
  bytes_processed: number;
  total_bytes: number | null;
  percent: number | null;
  indeterminate: boolean;
  current_item: string | null;
}

export interface InstallFailureDetail {
  code: string;
  message_key: string;
  retryable: boolean;
  blocked_reason: unknown;
}

export interface ProfileRecoveryView {
  profile_id: string;
  transaction_id: string | null;
  status: ProfileRecoveryStatus;
  phase: InstallPhase;
  profile_state: ProfileState;
  commit_stage: CommitStage | null;
  outcome: RecoveryOutcomeKind | null;
  lock_reason: ProfileLockReason | null;
  progress: InstallProgress;
  diagnostics: RecoveryDiagnosticCode[];
  failure: InstallFailureDetail | null;
  updated_at: string;
}

export interface RecoveryActivitySummary {
  checking_count: number;
  recovering_count: number;
  rolling_back_count: number;
  finalizing_commit_count: number;
  recovered_count: number;
  needs_repair_count: number;
}

export interface RecoveryActivitySnapshot {
  checking_startup: boolean;
  summary: RecoveryActivitySummary;
  profiles: ProfileRecoveryView[];
  updated_at: string;
}

export interface RecoveryChangedEvent {
  schema_version: number;
  sequence: number;
  timestamp: number;
  entity_id: string;
  profile: ProfileRecoveryView;
  summary: RecoveryActivitySummary;
}

export interface ProfileCardRecoveryState {
  profileId: string;
  status: ProfileRecoveryStatus;
  statusKey: TranslationKey;
  lockReasonKey: TranslationKey | null;
  isLocked: boolean;
  requiresRepair: boolean;
  indeterminate: boolean;
  percent: number | null;
  diagnostics: RecoveryDiagnosticCode[];
}

export interface GlobalActivityRecoveryItem {
  profileId: string;
  transactionId: string | null;
  status: ProfileRecoveryStatus;
  statusKey: TranslationKey;
  lockReasonKey: TranslationKey | null;
  indeterminate: boolean;
  percent: number | null;
}

const VALID_RECOVERY_STATUSES = new Set<string>([
  "checking_incomplete",
  "recovering",
  "rolling_back",
  "finalizing_commit",
  "recovered",
  "needs_repair",
]);

const VALID_LOCK_REASONS = new Set<string>([
  "checking_recovery",
  "recovering",
  "rolling_back",
  "finalizing_commit",
  "installing",
  "running",
  "deleting",
  "needs_repair",
  "busy",
]);

export function recoveryStatusMessageKey(
  status: ProfileRecoveryStatus,
): TranslationKey {
  switch (status) {
    case "checking_incomplete":
      return "install.recovery.checking_incomplete";
    case "recovering":
      return "install.recovery.recovering";
    case "rolling_back":
      return "install.recovery.rolling_back";
    case "finalizing_commit":
      return "install.recovery.finalizing_commit";
    case "recovered":
      return "install.recovery.recovered";
    case "needs_repair":
      return "install.recovery.needs_repair";
  }
}

export function profileLockReasonMessageKey(
  reason: ProfileLockReason | null | undefined,
): TranslationKey | null {
  if (!reason) return null;
  switch (reason.reason) {
    case "checking_recovery":
      return "install.lock.checking_recovery";
    case "recovering":
      return "install.lock.recovering";
    case "rolling_back":
      return "install.lock.rolling_back";
    case "finalizing_commit":
      return "install.lock.finalizing_commit";
    case "installing":
      return "install.lock.installing";
    case "running":
      return "install.lock.running";
    case "deleting":
      return "install.lock.deleting";
    case "needs_repair":
      return "install.lock.needs_repair";
    case "busy":
      return "install.lock.busy";
  }
}

export function toProfileCardRecoveryState(
  view: ProfileRecoveryView,
): ProfileCardRecoveryState {
  // Never synthesize a fake percentage when total volume is unknown.
  const indeterminate =
    view.progress.indeterminate || view.progress.total_bytes === null;
  const percent = indeterminate ? null : view.progress.percent;

  return {
    profileId: view.profile_id,
    status: view.status,
    statusKey: recoveryStatusMessageKey(view.status),
    lockReasonKey: profileLockReasonMessageKey(view.lock_reason),
    isLocked: view.lock_reason !== null && view.status !== "recovered",
    requiresRepair:
      view.status === "needs_repair" || view.profile_state === "needs_repair",
    indeterminate,
    percent,
    diagnostics: view.diagnostics,
  };
}

export function toGlobalActivityRecoveryItems(
  snapshot: Pick<RecoveryActivitySnapshot, "profiles">,
): GlobalActivityRecoveryItem[] {
  return snapshot.profiles.map((view) => {
    const indeterminate =
      view.progress.indeterminate || view.progress.total_bytes === null;
    return {
      profileId: view.profile_id,
      transactionId: view.transaction_id,
      status: view.status,
      statusKey: recoveryStatusMessageKey(view.status),
      lockReasonKey: profileLockReasonMessageKey(view.lock_reason),
      indeterminate,
      percent: indeterminate ? null : view.progress.percent,
    };
  });
}

export function isProfileRecoveryView(
  value: unknown,
): value is ProfileRecoveryView {
  if (!isRecord(value)) return false;
  if (
    typeof value.profile_id !== "string" ||
    (value.transaction_id !== null &&
      typeof value.transaction_id !== "string") ||
    typeof value.status !== "string" ||
    !VALID_RECOVERY_STATUSES.has(value.status) ||
    typeof value.phase !== "string" ||
    typeof value.profile_state !== "string" ||
    !isRecord(value.progress) ||
    !Array.isArray(value.diagnostics) ||
    typeof value.updated_at !== "string"
  ) {
    return false;
  }
  if (
    value.lock_reason !== null &&
    (!isRecord(value.lock_reason) ||
      typeof value.lock_reason.reason !== "string" ||
      !VALID_LOCK_REASONS.has(value.lock_reason.reason))
  ) {
    return false;
  }
  return (
    typeof value.progress.indeterminate === "boolean" &&
    (value.progress.percent === null ||
      typeof value.progress.percent === "number")
  );
}
