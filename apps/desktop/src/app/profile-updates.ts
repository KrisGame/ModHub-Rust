import type { TranslationKey } from "../shared/i18n/messages";
import type { GlobalActivityRecoveryItem } from "../shared/ipc/install";
import type {
  AlternativeDto,
  ConfirmationTokenDto,
  DownloadEstimateDto,
  PreviewIssueDto,
  PreviewPolicyInput,
  ReconciledActionDto,
} from "../shared/ipc/preview";
import type { ProfileLoader } from "../shared/ipc/profiles";
import {
  migrationStatusMessageKey,
  updateBlockReasonMessageKey,
  updateStatusMessageKey,
} from "../shared/ipc/updates";
import type {
  ApplyPlannedActionRequest,
  EnvironmentComparison,
  GlobalActivityInstallItem,
  IgnoredVersionEntry,
  MigrationChangeSummary,
  MigrationDecision,
  MigrationItemAssessment,
  PlanUpdatesRequest,
  ProfileMigrationPreviewDto,
  ProfileMigrationRequest,
  ProfileUpdateCheckReport,
  UpdateBlockReason,
  UpdateCheckEntry,
  UpdateItemStatus,
  UpdatePlanChangeSummary,
  UpdatePlanPreviewDto,
  UpdateScope,
  WorldAndConfigSafetyNotice,
} from "../shared/ipc/updates";

export interface VersionComparisonView {
  entryKey: string;
  title: string;
  installedVersion: string | null;
  installedFilename: string;
  candidateVersion: string | null;
  candidateFilename: string | null;
  versionOrder: string | null;
  sizeBytes: number | null;
  officialUrl: string | null;
}

export interface UpdateBlockReasonView {
  entryKey: string;
  statusKey: TranslationKey;
  reason: UpdateBlockReason | null;
  reasonKey: TranslationKey | null;
  autoSelectable: boolean;
}

export interface UpdateListState {
  profileId: string;
  report: ProfileUpdateCheckReport | null;
  selectedKeys: string[];
  ignoredVersions: IgnoredVersionEntry[];
  policy: PreviewPolicyInput;
  confirmations: ConfirmationTokenDto[];
  planPreview: UpdatePlanPreviewDto | null;
  focusedEntryKey: string | null;
}

export function defaultUpdatePolicy(): PreviewPolicyInput {
  return {
    channels: "release_only",
    allowed_sources: null,
    preferred_source: null,
    allow_source_alternatives: false,
    replace_compatible_installed: false,
  };
}

export function createUpdateListState(
  profileId: string,
  policy: PreviewPolicyInput = defaultUpdatePolicy(),
): UpdateListState {
  return {
    profileId,
    report: null,
    selectedKeys: [],
    ignoredVersions: [],
    policy,
    confirmations: [],
    planPreview: null,
    focusedEntryKey: null,
  };
}

export function applyUpdateCheckReport(
  state: UpdateListState,
  report: ProfileUpdateCheckReport,
): UpdateListState {
  const selectedKeys = report.entries
    .filter((e) => e.selected_by_default && e.auto_selectable)
    .map((e) => e.entry_key);
  return {
    ...state,
    report,
    selectedKeys,
    confirmations: [],
    planPreview: null,
  };
}

export function toggleUpdateSelection(
  state: UpdateListState,
  entryKey: string,
): UpdateListState {
  const entry = state.report?.entries.find((e) => e.entry_key === entryKey);
  if (!entry || (!entry.candidate && !entry.manual_route)) {
    return state;
  }
  const exists = state.selectedKeys.includes(entryKey);
  const selectedKeys = exists
    ? state.selectedKeys.filter((k) => k !== entryKey)
    : [...state.selectedKeys, entryKey];
  return {
    ...state,
    selectedKeys,
    confirmations: [],
    planPreview: null,
  };
}

export function selectAllEligibleUpdates(
  state: UpdateListState,
): UpdateListState {
  if (!state.report) return state;
  const selectedKeys = state.report.entries
    .filter((e) => e.status === "update_available" && e.auto_selectable)
    .map((e) => e.entry_key);
  return {
    ...state,
    selectedKeys,
    confirmations: [],
    planPreview: null,
  };
}

export function clearUpdateSelection(state: UpdateListState): UpdateListState {
  return {
    ...state,
    selectedKeys: [],
    confirmations: [],
    planPreview: null,
  };
}

export function ignoreUpdateCandidate(
  state: UpdateListState,
  entryKey: string,
): UpdateListState {
  const entry = state.report?.entries.find((e) => e.entry_key === entryKey);
  if (!entry?.candidate) return state;
  const ver = entry.candidate.candidate_version_id;
  const already = state.ignoredVersions.some(
    (item) =>
      item.entry_key === entryKey &&
      item.version.source === ver.source &&
      item.version.id === ver.id,
  );
  if (already) return state;
  return {
    ...state,
    selectedKeys: state.selectedKeys.filter((k) => k !== entryKey),
    ignoredVersions: [
      ...state.ignoredVersions,
      { entry_key: entryKey, version: ver },
    ],
    confirmations: [],
    planPreview: null,
  };
}

export function buildUpdatePlanRequest(
  state: UpdateListState,
  scopeOverride?: UpdateScope,
): PlanUpdatesRequest {
  const scope: UpdateScope =
    scopeOverride ??
    (state.selectedKeys.length === 1
      ? { kind: "single", entry_key: state.selectedKeys[0] }
      : state.selectedKeys.length > 1
        ? { kind: "selected", entry_keys: state.selectedKeys }
        : { kind: "all_eligible" });
  return {
    revision: crypto.randomUUID(),
    profile_id: state.profileId,
    scope,
    policy: state.policy,
    ignored_versions: state.ignoredVersions,
    confirmations: state.confirmations,
  };
}

export function toVersionComparisonView(
  entry: UpdateCheckEntry,
): VersionComparisonView {
  return {
    entryKey: entry.entry_key,
    title: entry.title,
    installedVersion: entry.current_version_number,
    installedFilename: entry.filename,
    candidateVersion: entry.candidate?.candidate_version ?? null,
    candidateFilename: entry.candidate?.candidate_filename ?? null,
    versionOrder: entry.candidate?.version_order ?? null,
    sizeBytes: entry.candidate?.size_bytes ?? null,
    officialUrl:
      entry.manual_route?.official_url ?? entry.candidate?.official_url ?? null,
  };
}

export function toUpdateBlockReasonView(
  entry: UpdateCheckEntry,
): UpdateBlockReasonView {
  return {
    entryKey: entry.entry_key,
    statusKey: updateStatusMessageKey(entry.status),
    reason: entry.block_reason,
    reasonKey: entry.block_reason
      ? updateBlockReasonMessageKey(entry.block_reason)
      : null,
    autoSelectable: entry.auto_selectable,
  };
}

export interface MigrationPreviewState {
  profileId: string;
  targetGameVersion: string;
  targetLoader: ProfileLoader;
  targetLoaderVersion: string | null;
  policy: PreviewPolicyInput;
  decisions: Record<string, MigrationDecision>;
  confirmations: ConfirmationTokenDto[];
  preview: ProfileMigrationPreviewDto | null;
  focusedEntryKey: string | null;
}

export function createMigrationPreviewState(
  profileId: string,
  targetGameVersion: string,
  targetLoader: ProfileLoader,
  targetLoaderVersion: string | null = null,
): MigrationPreviewState {
  return {
    profileId,
    targetGameVersion,
    targetLoader,
    targetLoaderVersion,
    policy: defaultUpdatePolicy(),
    decisions: {},
    confirmations: [],
    preview: null,
    focusedEntryKey: null,
  };
}

export function setMigrationEntryDecision(
  state: MigrationPreviewState,
  entryKey: string,
  decision: MigrationDecision,
): MigrationPreviewState {
  return {
    ...state,
    decisions: { ...state.decisions, [entryKey]: decision },
    confirmations: [],
    preview: null,
  };
}

export function setMigrationTargetEnvironment(
  state: MigrationPreviewState,
  targetGameVersion: string,
  targetLoader: ProfileLoader,
  targetLoaderVersion: string | null = null,
): MigrationPreviewState {
  return {
    ...state,
    targetGameVersion,
    targetLoader,
    targetLoaderVersion,
    decisions: {},
    confirmations: [],
    preview: null,
  };
}

export function buildMigrationPreviewRequest(
  state: MigrationPreviewState,
): ProfileMigrationRequest {
  return {
    revision: crypto.randomUUID(),
    profile_id: state.profileId,
    target_game_version: state.targetGameVersion,
    target_loader: state.targetLoader,
    target_loader_version: state.targetLoaderVersion,
    policy: state.policy,
    decisions: Object.entries(state.decisions).map(([entry_key, decision]) => ({
      entry_key,
      decision,
    })),
    confirmations: state.confirmations,
  };
}

export function buildApplyRequest(
  preview: Pick<
    UpdatePlanPreviewDto | ProfileMigrationPreviewDto,
    "profile_id" | "plan"
  >,
): ApplyPlannedActionRequest {
  return {
    profile_id: preview.profile_id,
    plan_revision: preview.plan.revision,
    expected_freshness: preview.plan.freshness,
  };
}

export interface ChangeSummaryView {
  kind: "updates" | "migration";
  canApply: boolean;
  blockedReasons: string[];
  downloadEstimate: DownloadEstimateDto;
  updateSummary: UpdatePlanChangeSummary | null;
  migrationSummary: MigrationChangeSummary | null;
  environmentComparison: EnvironmentComparison | null;
  worldSafety: WorldAndConfigSafetyNotice | null;
}

export function toUpdateChangeSummaryView(
  preview: UpdatePlanPreviewDto,
): ChangeSummaryView {
  return {
    kind: "updates",
    canApply: preview.can_apply,
    blockedReasons: preview.blocked_reasons,
    downloadEstimate: preview.plan.download_estimate,
    updateSummary: preview.summary,
    migrationSummary: null,
    environmentComparison: null,
    worldSafety: null,
  };
}

export function toMigrationChangeSummaryView(
  preview: ProfileMigrationPreviewDto,
): ChangeSummaryView {
  return {
    kind: "migration",
    canApply: preview.can_apply,
    blockedReasons: preview.blocked_reasons,
    downloadEstimate: preview.plan.download_estimate,
    updateSummary: null,
    migrationSummary: preview.summary,
    environmentComparison: preview.environment_comparison,
    worldSafety: preview.world_safety,
  };
}

export interface ContextDetailsPanelModel {
  entryKey: string;
  title: string;
  statusKey: TranslationKey;
  versionDiff: VersionComparisonView | null;
  blockReason: UpdateBlockReasonView | null;
  migrationItem: MigrationItemAssessment | null;
  plannedAction: ReconciledActionDto | null;
  relatedIssues: PreviewIssueDto[];
  alternatives: AlternativeDto[];
  worldSafetyNotice: WorldAndConfigSafetyNotice | null;
}

export function buildUpdateContextDetails(
  entry: UpdateCheckEntry,
  planPreview: UpdatePlanPreviewDto | null,
): ContextDetailsPanelModel {
  const plannedAction =
    planPreview?.plan.actions.find(
      (a) => a.installed?.key === entry.entry_key,
    ) ?? null;
  const relatedIssues = planPreview?.plan.issues ?? [];
  return {
    entryKey: entry.entry_key,
    title: entry.title,
    statusKey: updateStatusMessageKey(entry.status),
    versionDiff: toVersionComparisonView(entry),
    blockReason: toUpdateBlockReasonView(entry),
    migrationItem: null,
    plannedAction,
    relatedIssues,
    alternatives: planPreview?.plan.alternatives ?? [],
    worldSafetyNotice: null,
  };
}

export function buildMigrationContextDetails(
  item: MigrationItemAssessment,
  preview: ProfileMigrationPreviewDto,
): ContextDetailsPanelModel {
  const plannedAction =
    preview.plan.actions.find((a) => a.installed?.key === item.entry_key) ??
    null;
  return {
    entryKey: item.entry_key,
    title: item.title,
    statusKey: migrationStatusMessageKey(item.status),
    versionDiff: null,
    blockReason: null,
    migrationItem: item,
    plannedAction,
    relatedIssues: preview.plan.issues,
    alternatives: preview.plan.alternatives,
    worldSafetyNotice: preview.world_safety,
  };
}

export interface GlobalActivityPanelState {
  installs: GlobalActivityInstallItem[];
  recoveries: GlobalActivityRecoveryItem[];
  hasActiveWork: boolean;
}

export function buildGlobalActivityPanelState(
  installs: GlobalActivityInstallItem[],
  recoveries: GlobalActivityRecoveryItem[],
): GlobalActivityPanelState {
  const activeInstall = installs.some(
    (item) =>
      item.phase !== "completed" &&
      item.phase !== "cancelled" &&
      item.phase !== "failed",
  );
  const activeRecovery = recoveries.some(
    (item) => item.status !== "recovered" && item.status !== "needs_repair",
  );
  return {
    installs,
    recoveries,
    hasActiveWork: activeInstall || activeRecovery,
  };
}

export function countStatuses(
  entries: UpdateCheckEntry[],
): Record<UpdateItemStatus, number> {
  const counts: Record<UpdateItemStatus, number> = {
    update_available: 0,
    up_to_date: 0,
    pinned: 0,
    manual_file: 0,
    locally_modified: 0,
    untracked: 0,
    incompatible: 0,
    manual_route: 0,
    indeterminate: 0,
    metadata_unavailable: 0,
    unknown_origin: 0,
    disabled: 0,
  };
  for (const entry of entries) {
    counts[entry.status] += 1;
  }
  return counts;
}
