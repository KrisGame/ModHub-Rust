import { invoke } from "@tauri-apps/api/core";
import type { TranslationKey } from "../i18n/messages";
import { createAppError, isRecord, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";
import type { ProjectId, Source } from "./catalog";
import type {
  InstallPhase,
  InstallProgress,
  InstallFailureDetail,
} from "./install";
import type {
  ConfirmationTokenDto,
  ContentKind,
  FileId,
  FreshnessSnapshotDto,
  InstalledOrigin,
  InstallPlanDto,
  PinMode,
  PreviewPolicyInput,
  PreviewSide,
  RelationshipChoiceDto,
} from "./preview";
import { isPlanDto } from "./preview";
import type { ProfileLoader } from "./profiles";
import type { VersionId } from "./project";

export type ReleaseChannel = "release" | "beta" | "alpha" | { other: string };

export type UpdateScope =
  | { kind: "single"; entry_key: string }
  | { kind: "selected"; entry_keys: string[] }
  | { kind: "all_eligible" };

export type UpdateProtection =
  | "none"
  | "pinned_version"
  | "pinned_file"
  | "manual_file"
  | "locally_modified"
  | "untracked"
  | "unknown_origin"
  | "disabled";

export type UpdateItemStatus =
  | "update_available"
  | "up_to_date"
  | "pinned"
  | "manual_file"
  | "locally_modified"
  | "untracked"
  | "incompatible"
  | "manual_route"
  | "indeterminate"
  | "metadata_unavailable"
  | "unknown_origin"
  | "disabled";

export type UpdateBlockReason =
  | "pinned_version"
  | "pinned_file"
  | "manual_file"
  | "locally_modified"
  | "untracked_file"
  | "unknown_origin"
  | "disabled_file"
  | "indeterminate_version_order"
  | "no_compatible_version"
  | "manual_download_required"
  | "metadata_unavailable"
  | "source_excluded"
  | "dependency_conflict"
  | "reverse_dependency_conflict"
  | "profile_busy"
  | "profile_needs_repair";

export interface VersionDiffView {
  installed_version: string | null;
  installed_filename: string;
  candidate_version: string | null;
  candidate_filename: string;
  candidate_project: ProjectId;
  candidate_version_id: VersionId;
  candidate_file_id: FileId;
  version_order: string;
  channel: ReleaseChannel | null;
  source: Source;
  size_bytes: number | null;
  official_url: string | null;
}

export interface UpdateManualRouteView {
  file: FileId;
  official_url: string;
  reason: string;
}

export interface UpdateCheckEntry {
  entry_key: string;
  title: string;
  filename: string;
  content_kind: ContentKind;
  enabled: boolean;
  origin: InstalledOrigin;
  pin: PinMode;
  locally_modified: boolean;
  explicit: boolean;
  current_project: ProjectId | null;
  current_version: VersionId | null;
  current_file: FileId | null;
  current_version_number: string | null;
  protection: UpdateProtection;
  status: UpdateItemStatus;
  block_reason: UpdateBlockReason | null;
  auto_selectable: boolean;
  selected_by_default: boolean;
  candidate: VersionDiffView | null;
  manual_route: UpdateManualRouteView | null;
  compatibility_notes: string[];
}

export interface UpdateCheckSummary {
  total_entries: number;
  available_count: number;
  up_to_date_count: number;
  pinned_count: number;
  protected_count: number;
  incompatible_count: number;
  manual_route_count: number;
  indeterminate_count: number;
  unavailable_count: number;
  unknown_count: number;
  disabled_count: number;
}

export interface ProfileUpdateCheckReport {
  profile_id: string;
  profile_revision: string;
  snapshot_fingerprint: string;
  game_version: string;
  loader: ProfileLoader;
  loader_version: string | null;
  stale: boolean;
  complete: boolean;
  entries: UpdateCheckEntry[];
  summary: UpdateCheckSummary;
  warnings: string[];
}

export interface UpdatePlanChangeSummary {
  upgrades_count: number;
  replacements_count: number;
  new_dependencies_count: number;
  changed_dependencies_count: number;
  kept_count: number;
  conflict_count: number;
  confirmation_required_count: number;
  manual_route_count: number;
  unavailable_count: number;
}

export interface UpdatePlanPreviewDto {
  revision: string;
  profile_id: string;
  profile_revision: string;
  snapshot_fingerprint: string;
  can_apply: boolean;
  blocked_reasons: string[];
  check: ProfileUpdateCheckReport;
  summary: UpdatePlanChangeSummary;
  plan: InstallPlanDto;
}

export interface IgnoredVersionEntry {
  entry_key: string;
  version: VersionId;
}

export interface UpdateTargetOverride {
  entry_key: string;
  project: ProjectId;
  version: VersionId;
  file?: FileId | null;
}

export interface CheckUpdatesRequest {
  profile_id: string;
  entry_keys?: string[] | null;
  policy?: PreviewPolicyInput;
  ignored_versions?: IgnoredVersionEntry[];
  java_version?: string | null;
  side?: PreviewSide | null;
}

export interface PlanUpdatesRequest {
  revision: string;
  profile_id: string;
  scope: UpdateScope;
  policy?: PreviewPolicyInput;
  ignored_versions?: IgnoredVersionEntry[];
  target_overrides?: UpdateTargetOverride[];
  java_version?: string | null;
  side?: PreviewSide | null;
  datapack_world?: string | null;
  relationship_choices?: RelationshipChoiceDto[];
  confirmations?: ConfirmationTokenDto[];
}

export type MigrationDecision =
  | { kind: "auto" }
  | { kind: "keep" }
  | {
      kind: "replace_with";
      project: ProjectId;
      version: VersionId;
      file?: FileId | null;
    }
  | { kind: "disable" }
  | { kind: "remove" };

export type MigrationDecisionKind =
  "auto" | "keep" | "replace_with" | "disable" | "remove";

export interface MigrationEntryDecision {
  entry_key: string;
  decision: MigrationDecision;
}

export type MigrationItemStatus =
  | "keep"
  | "upgrade"
  | "downgrade"
  | "replace"
  | "replace_with_alternative"
  | "manual_route"
  | "manual_resolution"
  | "disabled"
  | "removed"
  | "disabled_preserved"
  | "missing";

export type MigrationReasonCode =
  | "already_compatible"
  | "target_upgrade_available"
  | "target_version_replacement"
  | "target_downgrade_required"
  | "verified_cross_source_alternative"
  | "no_compatible_version_for_target"
  | "cross_loader_not_guaranteed"
  | "vanilla_target_disallows_mod_loader"
  | "indeterminate_version_order"
  | "manual_download_required"
  | "metadata_unavailable"
  | "protected_file_requires_confirmation"
  | "unknown_origin_needs_review"
  | "disabled_by_user"
  | "removed_by_user"
  | "disabled_preserved"
  | "missing_from_disk"
  | "dependency_conflict"
  | "reverse_dependency_conflict";

export interface EnvironmentComparison {
  source_game_version: string;
  source_loader: ProfileLoader;
  source_loader_version: string | null;
  target_game_version: string;
  target_loader: ProfileLoader;
  target_loader_version: string | null;
  game_version_changed: boolean;
  loader_changed: boolean;
  loader_version_changed: boolean;
  cross_loader_transition: boolean;
}

export interface WorldAndConfigSafetyNotice {
  saves_preserved: boolean;
  config_preserved: boolean;
  auto_conversion_performed: boolean;
  backup_required: boolean;
  world_compatibility_guaranteed: boolean;
  world_count: number;
  notice_codes: string[];
}

export interface MigrationItemAssessment {
  entry_key: string;
  title: string;
  filename: string;
  content_kind: ContentKind;
  origin: InstalledOrigin;
  pin: PinMode;
  locally_modified: boolean;
  status: MigrationItemStatus;
  reason_codes: MigrationReasonCode[];
  current_version_number: string | null;
  target_project: ProjectId | null;
  target_version: VersionId | null;
  target_file: FileId | null;
  target_version_number: string | null;
  target_filename: string | null;
  target_source: Source | null;
  available_decisions: MigrationDecisionKind[];
  chosen_decision: MigrationDecisionKind;
  manual_route: UpdateManualRouteView | null;
  confirmation_required: boolean;
}

export interface MigrationChangeSummary {
  total_entries: number;
  keep_count: number;
  upgrade_count: number;
  downgrade_count: number;
  replace_count: number;
  alternative_count: number;
  disable_count: number;
  remove_count: number;
  manual_resolution_count: number;
  manual_route_count: number;
  disabled_preserved_count: number;
  missing_count: number;
  new_dependencies_count: number;
  changed_dependencies_count: number;
  conflict_count: number;
  confirmation_required_count: number;
}

export interface ProfileMigrationRequest {
  revision: string;
  profile_id: string;
  target_game_version: string;
  target_loader: ProfileLoader;
  target_loader_version?: string | null;
  java_version?: string | null;
  side?: PreviewSide | null;
  datapack_world?: string | null;
  policy?: PreviewPolicyInput;
  decisions?: MigrationEntryDecision[];
  relationship_choices?: RelationshipChoiceDto[];
  confirmations?: ConfirmationTokenDto[];
}

export interface ProfileMigrationPreviewDto {
  revision: string;
  profile_id: string;
  profile_revision: string;
  snapshot_fingerprint: string;
  environment_comparison: EnvironmentComparison;
  world_safety: WorldAndConfigSafetyNotice;
  items: MigrationItemAssessment[];
  summary: MigrationChangeSummary;
  warnings: string[];
  can_apply: boolean;
  blocked_reasons: string[];
  plan: InstallPlanDto;
}

export interface ApplyPlannedActionRequest {
  profile_id: string;
  plan_revision: string;
  expected_freshness: FreshnessSnapshotDto;
}

export interface InstallTransactionView {
  transaction_id: string;
  profile_id: string;
  job_id: string | null;
  source_revision: string;
  target_revision: string;
  state: string;
  phase: InstallPhase;
  commit_stage: string;
  progress: InstallProgress;
  counts: {
    install: number;
    keep: number;
    upgrade: number;
    downgrade: number;
    replace: number;
    remove: number;
  };
  failure: InstallFailureDetail | null;
  cancellable: boolean;
  updated_at: string;
}

export interface ProfileBackupSummary {
  transaction_id: string | null;
  backup_id: string;
  profile_id: string;
  profile_revision: string;
  reason: string;
  source_game_version: string;
  source_loader: ProfileLoader;
  source_loader_version: string | null;
  target_game_version: string | null;
  target_loader: ProfileLoader | null;
  target_loader_version: string | null;
  file_count: number;
  total_bytes: number;
  world_compatibility_guaranteed: boolean;
  created_at: string;
}

export interface GlobalActivityInstallItem {
  transactionId: string;
  profileId: string;
  phase: InstallPhase;
  phaseKey: TranslationKey;
  indeterminate: boolean;
  percent: number | null;
  currentItem: string | null;
  cancellable: boolean;
}

export function updateStatusMessageKey(
  status: UpdateItemStatus,
): TranslationKey {
  switch (status) {
    case "update_available":
      return "updates.status.update_available";
    case "up_to_date":
      return "updates.status.up_to_date";
    case "pinned":
      return "updates.status.pinned";
    case "manual_file":
      return "updates.status.manual_file";
    case "locally_modified":
      return "updates.status.locally_modified";
    case "untracked":
      return "updates.status.untracked";
    case "incompatible":
      return "updates.status.incompatible";
    case "manual_route":
      return "updates.status.manual_route";
    case "indeterminate":
      return "updates.status.indeterminate";
    case "metadata_unavailable":
      return "updates.status.metadata_unavailable";
    case "unknown_origin":
      return "updates.status.unknown_origin";
    case "disabled":
      return "updates.status.disabled";
  }
}

export function updateBlockReasonMessageKey(
  reason: UpdateBlockReason,
): TranslationKey {
  switch (reason) {
    case "pinned_version":
      return "updates.block.pinned_version";
    case "pinned_file":
      return "updates.block.pinned_file";
    case "manual_file":
      return "updates.block.manual_file";
    case "locally_modified":
      return "updates.block.locally_modified";
    case "untracked_file":
      return "updates.block.untracked_file";
    case "unknown_origin":
      return "updates.block.unknown_origin";
    case "disabled_file":
      return "updates.block.disabled_file";
    case "indeterminate_version_order":
      return "updates.block.indeterminate_version_order";
    case "no_compatible_version":
      return "updates.block.no_compatible_version";
    case "manual_download_required":
      return "updates.block.manual_download_required";
    case "metadata_unavailable":
      return "updates.block.metadata_unavailable";
    case "source_excluded":
      return "updates.block.source_excluded";
    case "dependency_conflict":
      return "updates.block.dependency_conflict";
    case "reverse_dependency_conflict":
      return "updates.block.reverse_dependency_conflict";
    case "profile_busy":
      return "updates.block.profile_busy";
    case "profile_needs_repair":
      return "updates.block.profile_needs_repair";
  }
}

export function migrationStatusMessageKey(
  status: MigrationItemStatus,
): TranslationKey {
  switch (status) {
    case "keep":
      return "migration.status.keep";
    case "upgrade":
      return "migration.status.upgrade";
    case "downgrade":
      return "migration.status.downgrade";
    case "replace":
      return "migration.status.replace";
    case "replace_with_alternative":
      return "migration.status.replace_with_alternative";
    case "manual_route":
      return "migration.status.manual_route";
    case "manual_resolution":
      return "migration.status.manual_resolution";
    case "disabled":
      return "migration.status.disabled";
    case "removed":
      return "migration.status.removed";
    case "disabled_preserved":
      return "migration.status.disabled_preserved";
    case "missing":
      return "migration.status.missing";
  }
}

export function installPhaseMessageKey(phase: InstallPhase): TranslationKey {
  switch (phase) {
    case "preparing":
      return "activity.install.preparing";
    case "downloading":
      return "activity.install.downloading";
    case "verifying":
      return "activity.install.verifying";
    case "backing_up":
      return "activity.install.backing_up";
    case "installing":
      return "activity.install.installing";
    case "committing":
      return "activity.install.committing";
    case "completed":
      return "activity.install.completed";
    case "cancelled":
      return "activity.install.cancelled";
    case "failed":
      return "activity.install.failed";
    case "checking_recovery":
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

export function toGlobalActivityInstallItem(
  view: InstallTransactionView,
): GlobalActivityInstallItem {
  const indeterminate =
    view.progress.indeterminate || view.progress.total_bytes === null;
  return {
    transactionId: view.transaction_id,
    profileId: view.profile_id,
    phase: view.phase,
    phaseKey: installPhaseMessageKey(view.phase),
    indeterminate,
    percent: indeterminate ? null : view.progress.percent,
    currentItem: view.progress.current_item,
    cancellable: view.cancellable,
  };
}

function strings(value: unknown) {
  return (
    Array.isArray(value) && value.every((item) => typeof item === "string")
  );
}
function isEntry(value: unknown): value is Record<string, unknown> {
  return (
    isRecord(value) &&
    typeof value.entry_key === "string" &&
    typeof value.title === "string" &&
    typeof value.filename === "string" &&
    typeof value.status === "string"
  );
}
function isUpdateCheckReport(
  value: unknown,
): value is ProfileUpdateCheckReport {
  return (
    isRecord(value) &&
    typeof value.profile_id === "string" &&
    typeof value.profile_revision === "string" &&
    typeof value.snapshot_fingerprint === "string" &&
    typeof value.complete === "boolean" &&
    typeof value.stale === "boolean" &&
    strings(value.warnings) &&
    Array.isArray(value.entries) &&
    value.entries.every(
      (e: unknown) =>
        isEntry(e) &&
        !!updateStatusMessageKey(e.status as UpdateItemStatus) &&
        typeof e.auto_selectable === "boolean" &&
        typeof e.selected_by_default === "boolean" &&
        strings(e.compatibility_notes) &&
        (e.candidate === null ||
          (isRecord(e.candidate) &&
            isRecord(e.candidate.candidate_file_id) &&
            isRecord(e.candidate.candidate_version_id) &&
            isRecord(e.candidate.candidate_project))),
    ) &&
    isRecord(value.summary)
  );
}

function isPreview(value: unknown): value is Record<string, unknown> {
  if (!isRecord(value) || !isPlanDto(value.plan)) return false;
  const p = value.plan;
  return (
    typeof value.profile_id === "string" &&
    typeof value.profile_revision === "string" &&
    typeof value.snapshot_fingerprint === "string" &&
    typeof value.revision === "string" &&
    typeof value.can_apply === "boolean" &&
    strings(value.blocked_reasons) &&
    isRecord(value.summary) &&
    p.revision === value.revision &&
    p.freshness.revision === value.revision &&
    p.freshness.profile_revision === value.profile_revision &&
    p.freshness.snapshot_fingerprint === value.snapshot_fingerprint &&
    Array.isArray(p.rejected_confirmations) &&
    Array.isArray(p.selections) &&
    Array.isArray(p.compatibility_findings) &&
    Array.isArray(p.alternatives) &&
    Array.isArray(p.alternative_search?.incomplete) &&
    p.actions.every(
      (a) =>
        isRecord(a) &&
        strings(a.causes) &&
        strings(a.conflict_reasons) &&
        isRecord(a.target_location) &&
        (!a.confirmation ||
          (isRecord(a.confirmation.token) && strings(a.confirmation.reasons))),
    )
  );
}
function isUpdatePlanPreview(value: unknown): value is UpdatePlanPreviewDto {
  return (
    isPreview(value) &&
    isUpdateCheckReport(value.check) &&
    value.check.profile_id === value.profile_id &&
    value.check.profile_revision === value.profile_revision
  );
}
function isMigrationPreview(
  value: unknown,
): value is ProfileMigrationPreviewDto {
  return (
    isPreview(value) &&
    isRecord(value.environment_comparison) &&
    isRecord(value.world_safety) &&
    strings(value.warnings) &&
    Array.isArray(value.items) &&
    value.items.every(
      (i: unknown) =>
        isEntry(i) &&
        !!migrationStatusMessageKey(i.status as MigrationItemStatus) &&
        strings(i.reason_codes) &&
        strings(i.available_decisions),
    )
  );
}

export function isTransactionView(
  value: unknown,
): value is InstallTransactionView {
  return (
    isRecord(value) &&
    typeof value.transaction_id === "string" &&
    typeof value.profile_id === "string" &&
    typeof value.state === "string" &&
    isRecord(value.progress)
  );
}

function isBackupSummaryList(value: unknown): value is ProfileBackupSummary[] {
  return (
    Array.isArray(value) &&
    value.every(
      (item) =>
        isRecord(item) &&
        typeof item.backup_id === "string" &&
        (item.transaction_id === null ||
          typeof item.transaction_id === "string") &&
        typeof item.file_count === "number" &&
        typeof item.total_bytes === "number" &&
        typeof item.profile_id === "string" &&
        typeof item.world_compatibility_guaranteed === "boolean",
    )
  );
}

export async function checkProfileUpdates(
  request: CheckUpdatesRequest,
): Promise<IpcResult<ProfileUpdateCheckReport>> {
  try {
    const data = await invoke<unknown>("check_profile_updates", { request });
    if (!isUpdateCheckReport(data) || data.profile_id !== request.profile_id) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function planProfileUpdates(
  request: PlanUpdatesRequest,
): Promise<IpcResult<UpdatePlanPreviewDto>> {
  try {
    const data = await invoke<unknown>("plan_profile_updates", { request });
    if (
      !isUpdatePlanPreview(data) ||
      data.profile_id !== request.profile_id ||
      data.revision !== request.revision
    ) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function applyProfileUpdates(
  request: ApplyPlannedActionRequest,
): Promise<IpcResult<InstallTransactionView>> {
  try {
    const data = await invoke<unknown>("apply_profile_updates", { request });
    if (!isTransactionView(data)) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function previewProfileMigration(
  request: ProfileMigrationRequest,
): Promise<IpcResult<ProfileMigrationPreviewDto>> {
  try {
    const data = await invoke<unknown>("preview_profile_migration", {
      request,
    });
    if (
      !isMigrationPreview(data) ||
      data.profile_id !== request.profile_id ||
      data.revision !== request.revision ||
      data.environment_comparison.target_game_version !==
        request.target_game_version.trim() ||
      data.environment_comparison.target_loader !== request.target_loader ||
      data.environment_comparison.target_loader_version !==
        (request.target_loader_version?.trim() || null)
    ) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function applyProfileMigration(
  request: ApplyPlannedActionRequest,
): Promise<IpcResult<InstallTransactionView>> {
  try {
    const data = await invoke<unknown>("apply_profile_migration", { request });
    if (!isTransactionView(data)) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function cancelProfilePlan(
  revision: string,
): Promise<IpcResult<void>> {
  try {
    await invoke("cancel_profile_plan", { revision });
    return { ok: true, data: undefined };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function listProfileBackups(
  profileId: string,
): Promise<IpcResult<ProfileBackupSummary[]>> {
  try {
    const data = await invoke<unknown>("list_profile_backups", {
      profile_id: profileId,
    });
    if (!isBackupSummaryList(data)) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
