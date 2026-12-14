import { invoke } from "@tauri-apps/api/core";
import { listenActivityEvent } from "./activity-events";
import { createAppError, normalizeIpcError, isRecord } from "./app-error";
import type { IpcResult } from "./app-error";
import type { ProjectId, Source } from "./catalog";
import type { AssessedRelationship, ProjectFile, VersionId } from "./project";

export type PlanStatus = "fully_resolved" | "partially_resolved" | "blocked";
export type ChannelPolicy = "release_only" | "include_beta" | "include_alpha";
export type PreviewSide = "client" | "server";
export type PreviewLoader = "fabric" | "forge" | "neo_forge" | "quilt";
export type ContentKind =
  | "mod"
  | "resource_pack"
  | "shader_pack"
  | "data_pack"
  | "world"
  | "modpack"
  | { other: string };

export type FileId = ProjectFile["id"];

export interface SelectionDto {
  project: ProjectId;
  version: VersionId;
  file: FileId | null;
}

export interface PreviewSelectionInput {
  project: ProjectId;
  version: VersionId;
  file?: FileId | null;
  kind?: ContentKind | null;
}

export interface PreviewPolicyInput {
  channels: ChannelPolicy;
  allowed_sources: Source[] | null;
  preferred_source: Source | null;
  allow_source_alternatives: boolean;
  replace_compatible_installed: boolean;
}

export type RelationArtifactDto =
  { scope: "version"; id: VersionId } | { scope: "file"; id: FileId };

export interface RelationshipChoiceDto {
  origin: {
    project: ProjectId;
    artifact: RelationArtifactDto | null;
  };
  target: {
    project: ProjectId | null;
    artifact: RelationArtifactDto | null;
    filename: string | null;
    declared_mod_id: string | null;
  };
  kind: AssessedRelationship["kind"];
  context: {
    game_versions: string[] | null;
    loaders: (string | { other: string })[] | null;
    version_constraint: string | null;
  };
}

export type InstalledOrigin = "managed" | "manual" | "unknown";
export type PinMode = "none" | "version" | "file";

export type InstalledEntryStatus =
  | "managed"
  | "manual"
  | "untracked"
  | "locally_modified"
  | "missing"
  | "disabled";

export type MetadataReliability =
  | "verified_lockfile_and_local"
  | "verified_lockfile_hash_only"
  | "local_descriptor_only"
  | "unverified_lockfile_no_hash"
  | "unavailable";

export type LockfileStatusSummary =
  | { status: "missing" }
  | {
      status: "valid";
      schema_version: number;
      profile_revision: string;
      entry_count: number;
    }
  | { status: "unsupported_version"; schema_version: number }
  | { status: "corrupted"; reason: string };

export type SnapshotWarningDto =
  | { code: "lockfile_corrupted"; reason: string }
  | { code: "lockfile_unsupported_version"; schema_version: number }
  | { code: "scan_limit_reached"; limit: string }
  | { code: "concurrent_change_detected" }
  | { code: "corrupt_archive"; relative_path: string }
  | { code: "unsafe_archive"; relative_path: string }
  | { code: "unreadable_file"; relative_path: string }
  | { code: "file_too_large"; relative_path: string }
  | { code: "case_collision"; relative_path: string };

export interface ProfileInstalledEntryDto {
  key: string;
  status: InstalledEntryStatus;
  content_kind: ContentKind;
  relative_path: string;
  filename: string;
  metadata_title?: string | null;
  enabled: boolean;
  present_on_disk: boolean;
  in_lockfile: boolean;
  origin: InstalledOrigin;
  pin: PinMode;
  explicit: boolean;
  locally_modified: boolean;
  metadata_reliability: MetadataReliability;
  project: ProjectId | null;
  version: VersionId | null;
  file: FileId | null;
  version_number: string | null;
  declared_mod_ids: string[];
  size_bytes: number | null;
  actual_sha256: string | null;
  expected_sha256: string | null;
  provenance: PublicProvenanceDto;
}

export interface SnapshotCountsDto {
  managed: number;
  manual: number;
  untracked: number;
  locally_modified: number;
  missing: number;
  disabled: number;
}

export interface ProfileInstalledSnapshotDto {
  profile_id: string;
  profile_revision: string;
  lockfile: LockfileStatusSummary;
  entries: ProfileInstalledEntryDto[];
  counts: SnapshotCountsDto;
  warnings: SnapshotWarningDto[];
  complete: boolean;
  stale: boolean;
  truncated: boolean;
  state_fingerprint: string;
}

export type RemovalRequestInput =
  { kind: "by_key"; key: string } | { kind: "by_file"; file: FileId };

export interface ConfirmationTokenDto {
  revision: string;
  profile_revision: string;
  snapshot_fingerprint: string;
  action_fingerprint: string;
}

export interface PreviewRequest {
  revision: string;
  profile_id?: string | null;
  game_version: string;
  loader: PreviewLoader | { other: string };
  loader_version?: string | null;
  java_version?: string | null;
  side?: PreviewSide | null;
  datapack_world?: string | null;
  roots: PreviewSelectionInput[];
  policy: PreviewPolicyInput;
  relationship_choices: RelationshipChoiceDto[];
  removals: RemovalRequestInput[];
  confirmations: ConfirmationTokenDto[];
}

export interface FreshnessSnapshotDto {
  revision: string;
  profile_revision: string;
  snapshot_fingerprint: string;
}

export interface VerifyFreshnessRequest {
  expected: FreshnessSnapshotDto;
  request: PreviewRequest;
}

export interface FreshnessCheckDto {
  fresh: boolean;
  current: FreshnessSnapshotDto;
  reasons: string[];
}

export interface PublicProvenanceDto {
  api_version: string | null;
  fetched_at_unix_ms: number | null;
  official_url: string | null;
}

export interface TargetLocationDto {
  bucket:
    | "mods"
    | "resourcepacks"
    | "shaderpacks"
    | "datapacks"
    | "saves"
    | "unknown";
  path_label: string;
  requires_world: boolean;
}

export interface InstalledArtifactDto {
  key: string;
  selection: SelectionDto | null;
  version_number: string | null;
  filename: string;
  in_lockfile: boolean;
  origin: InstalledOrigin;
  pin: PinMode;
  locally_modified: boolean;
  provenance: PublicProvenanceDto;
}

export interface ManualDownloadDto {
  file: FileId;
  official_url: string;
  reason: string;
}

export interface ConfirmationRequirementDto {
  token: ConfirmationTokenDto;
  reasons: string[];
}

export interface DependentImpactDto {
  installed_key: string;
  selection: SelectionDto;
  kind: string;
  constraint: string | null;
}

export interface CoverageGapDto {
  installed_key: string;
  reason: string;
}

export interface ReverseDependencyImpactDto {
  coverage: "complete" | "partial" | "unavailable";
  dependents: DependentImpactDto[];
  coverage_gaps: CoverageGapDto[];
}

export type ReconciledActionKind =
  | "install"
  | "keep"
  | "upgrade"
  | "downgrade"
  | "replace"
  | "remove"
  | "manual"
  | "requires_confirmation"
  | "conflict"
  | "unavailable";

export interface ReconciledActionDto {
  kind: ReconciledActionKind;
  proposed_kind: string | null;
  version_order: string | null;
  replace_reason: string | null;
  remove_reason: string | null;
  conflict_reasons: string[];
  target_location: TargetLocationDto;
  installed: InstalledArtifactDto | null;
  target: SelectionDto | null;
  target_filename: string | null;
  target_size_bytes: number | null;
  target_version_number: string | null;
  target_provenance: PublicProvenanceDto | null;
  selected_by_user: boolean;
  causes: string[];
  confirmation: ConfirmationRequirementDto | null;
  confirmed: boolean;
  reverse_impact: ReverseDependencyImpactDto | null;
  manual_download: ManualDownloadDto | null;
}

export interface PreviewRelationshipDto {
  from_project: ProjectId;
  from_version: VersionId;
  to_project: ProjectId | null;
  to_version: VersionId | null;
  role:
    | "required"
    | "runtime"
    | "incompatible"
    | "advisory"
    | "inferred"
    | "uncertain";
  selected_by_user: boolean;
  selectable: boolean;
  choice: RelationshipChoiceDto | null;
  relationship: AssessedRelationship;
}

export interface CompatibilityReasonDto {
  field: string;
  code: string;
  expected: string[];
  actual: string | null;
}

export interface CompatibilityFindingDto {
  state: string;
  subject: string;
  reasons: CompatibilityReasonDto[];
}

export interface PreviewIssueDto {
  code: string;
  root: SelectionDto | null;
  detail: string | null;
}

export type AlternativeChangeDto =
  | { kind: "replace_root"; from: SelectionDto; to: SelectionDto }
  | {
      kind: "select_dependency";
      from: SelectionDto | null;
      to: SelectionDto;
    }
  | { kind: "omit_relationship"; choice: RelationshipChoiceDto };

export interface AlternativeDto {
  change: AlternativeChangeDto;
  resolves_count: number;
  files: SelectionDto[];
  manual_downloads: ManualDownloadDto[];
}

export interface AlternativeSearchDto {
  checked: number;
  incomplete: string[];
}

export interface OrphanSuggestionDto {
  installed: InstalledArtifactDto;
  reverse_impact: ReverseDependencyImpactDto;
}

export interface RejectedConfirmationDto {
  token: ConfirmationTokenDto;
  reason: string;
}

export interface DownloadEstimateDto {
  files: number;
  known_bytes: string;
  unknown_sizes: number;
}

export interface InstallPlanDto {
  plan_id?: string | null;
  revision: string;
  status: PlanStatus;
  environment: {
    game_version: string;
    loader: string | { other: string };
    loader_version: string | null;
    java_version: string | null;
    side: PreviewSide | null;
  };
  datapack_world: string | null;
  datapack_world_required: boolean;
  selections: SelectionDto[];
  policy: PreviewPolicyInput;
  download_estimate: DownloadEstimateDto;
  freshness: FreshnessSnapshotDto;
  reverse_coverage: "complete" | "partial" | "unavailable";
  compatibility_state: string;
  compatibility_findings: CompatibilityFindingDto[];
  actions: ReconciledActionDto[];
  relationships: PreviewRelationshipDto[];
  issues: PreviewIssueDto[];
  alternatives: AlternativeDto[];
  alternative_search: AlternativeSearchDto;
  orphan_suggestions: OrphanSuggestionDto[];
  rejected_confirmations: RejectedConfirmationDto[];
  profile_snapshot?: ProfileInstalledSnapshotDto | null;
}

export function isPlanDto(value: unknown): value is InstallPlanDto {
  if (!value || typeof value !== "object") return false;
  const obj = value as Record<string, unknown>;
  return (
    typeof obj.revision === "string" &&
    (obj.plan_id == null || typeof obj.plan_id === "string") &&
    (obj.status === "fully_resolved" ||
      obj.status === "partially_resolved" ||
      obj.status === "blocked") &&
    Array.isArray(obj.actions) &&
    Array.isArray(obj.relationships) &&
    Array.isArray(obj.issues) &&
    typeof obj.download_estimate === "object" &&
    obj.download_estimate !== null &&
    typeof obj.freshness === "object" &&
    obj.freshness !== null
  );
}

export type PreflightStage = "downloading" | "analyzing" | "resolving";
export async function previewInstallation(
  request: PreviewRequest,
  pins?: PinMode[],
  preflight?: {
    active: () => boolean;
    report: (stage: PreflightStage) => void;
  },
): Promise<IpcResult<InstallPlanDto>> {
  let off: (() => void) | undefined;
  try {
    if (preflight && pins) {
      off = await listenActivityEvent("preview:preflight", (payload) => {
        if (
          isRecord(payload) &&
          payload.revision === request.revision &&
          preflight.active() &&
          (payload.stage === "downloading" ||
            payload.stage === "analyzing" ||
            payload.stage === "resolving")
        )
          preflight.report(payload.stage);
      });
      if (!preflight.active())
        return { ok: false, error: createAppError("PROVIDER_CANCELLED") };
    }
    const data = await invoke<unknown>(
      "preview_installation",
      pins
        ? { request, pins, ...(preflight ? { preflight: true } : {}) }
        : { request },
    );
    if (!isPlanDto(data)) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  } finally {
    off?.();
  }
}

export async function cancelInstallationPreview(
  revision: string,
): Promise<IpcResult<void>> {
  try {
    await invoke("cancel_installation_preview", { revision });
    return { ok: true, data: undefined };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function verifyPreviewFreshness(
  request: VerifyFreshnessRequest,
): Promise<IpcResult<FreshnessCheckDto>> {
  try {
    const data = await invoke<FreshnessCheckDto>("verify_preview_freshness", {
      request,
    });
    if (
      !data ||
      typeof data.fresh !== "boolean" ||
      !Array.isArray(data.reasons)
    ) {
      return { ok: false, error: createAppError("PROVIDER_INVALID_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export function formatKnownBytes(bytesText: string, locale: string): string {
  let bytes: bigint;
  try {
    bytes = BigInt(bytesText);
  } catch {
    return bytesText;
  }
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  if (bytes < 1024n) {
    return `${new Intl.NumberFormat(locale).format(Number(bytes))} ${units[0]}`;
  }
  let unitIndex = 0;
  let scaled = bytes * 10n;
  while (scaled >= 10240n && unitIndex < units.length - 1) {
    scaled = scaled / 1024n;
    unitIndex += 1;
  }
  const value = Number(scaled) / 10;
  const formatted = new Intl.NumberFormat(locale, {
    maximumFractionDigits: 1,
  }).format(value);
  return `${formatted} ${units[unitIndex]}`;
}
