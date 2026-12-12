import { invoke } from "@tauri-apps/api/core";
import { createAppError, isRecord, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";
import type { ProjectId } from "./catalog";
import type {
  ContentKind,
  FileId,
  PinMode,
  PreviewLoader,
  PreviewPolicyInput,
  PreviewSide,
  ProfileInstalledSnapshotDto,
  RelationshipChoiceDto,
  RemovalRequestInput,
} from "./preview";
import type { VersionId } from "./project";

export interface DraftSelectionRecord {
  project: ProjectId;
  version: VersionId;
  file?: FileId | null;
  kind?: ContentKind | null;
  pin?: PinMode;
}

export interface DraftRelationshipChoice extends RelationshipChoiceDto {
  inferred?: boolean;
}

export interface DraftPinDecision {
  target_key: string;
  mode: PinMode;
}

export interface SaveDraftInput {
  profile_id?: string | null;
  draft_revision: string;
  game_version: string;
  loader: PreviewLoader | { other: string };
  loader_version?: string | null;
  java_version?: string | null;
  side?: PreviewSide | null;
  datapack_world?: string | null;
  selections: DraftSelectionRecord[];
  policy: PreviewPolicyInput;
  relationship_choices: DraftRelationshipChoice[];
  pins: DraftPinDecision[];
  removals: RemovalRequestInput[];
}

export interface PersistentDraft {
  schema_version: number;
  profile_id: string | null;
  profile_revision: string | null;
  draft_revision: string;
  game_version: string;
  loader: PreviewLoader | { other: string };
  loader_version: string | null;
  java_version: string | null;
  side: PreviewSide | null;
  datapack_world: string | null;
  selections: DraftSelectionRecord[];
  policy: PreviewPolicyInput;
  relationship_choices: DraftRelationshipChoice[];
  pins: DraftPinDecision[];
  removals: RemovalRequestInput[];
  updated_at: string;
}

export type DraftLoadOutcome =
  | { status: "not_found" }
  | {
      status: "loaded";
      draft: PersistentDraft;
      profile_revision_changed: boolean;
      current_profile_revision: string | null;
      recalculation_required: boolean;
    }
  | { status: "unsupported_version"; schema_version: number }
  | { status: "corrupted"; reason: string };

export interface DeleteDraftResult {
  deleted: boolean;
}

function isPersistentDraft(value: unknown): value is PersistentDraft {
  if (!isRecord(value)) return false;
  return (
    typeof value.schema_version === "number" &&
    (value.profile_id === null || typeof value.profile_id === "string") &&
    (value.profile_revision === null ||
      typeof value.profile_revision === "string") &&
    typeof value.draft_revision === "string" &&
    typeof value.game_version === "string" &&
    Array.isArray(value.selections) &&
    isRecord(value.policy) &&
    Array.isArray(value.relationship_choices) &&
    Array.isArray(value.pins) &&
    Array.isArray(value.removals) &&
    typeof value.updated_at === "string"
  );
}

function isDraftLoadOutcome(value: unknown): value is DraftLoadOutcome {
  if (!isRecord(value) || typeof value.status !== "string") return false;
  if (value.status === "not_found") return true;
  if (value.status === "unsupported_version") {
    return typeof value.schema_version === "number";
  }
  if (value.status === "corrupted") {
    return typeof value.reason === "string";
  }
  if (value.status === "loaded") {
    return (
      isPersistentDraft(value.draft) &&
      typeof value.profile_revision_changed === "boolean" &&
      (value.current_profile_revision === null ||
        typeof value.current_profile_revision === "string") &&
      typeof value.recalculation_required === "boolean"
    );
  }
  return false;
}

function isProfileSnapshot(
  value: unknown,
): value is ProfileInstalledSnapshotDto {
  if (!isRecord(value)) return false;
  return (
    typeof value.profile_id === "string" &&
    typeof value.profile_revision === "string" &&
    isRecord(value.lockfile) &&
    Array.isArray(value.entries) &&
    isRecord(value.counts) &&
    Array.isArray(value.warnings) &&
    typeof value.complete === "boolean" &&
    typeof value.stale === "boolean" &&
    typeof value.truncated === "boolean" &&
    typeof value.state_fingerprint === "string"
  );
}

export async function getBuildDraft(
  profileId?: string | null,
): Promise<IpcResult<DraftLoadOutcome>> {
  try {
    const args = profileId != null ? { profile_id: profileId } : {};
    const data = await invoke<unknown>("get_build_draft", args);
    if (!isDraftLoadOutcome(data)) {
      return { ok: false, error: createAppError("INVALID_DRAFT_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function saveBuildDraft(
  draft: SaveDraftInput,
  expected?: string | null,
): Promise<IpcResult<PersistentDraft>> {
  try {
    const data = await invoke<unknown>(
      "save_build_draft",
      expected === undefined
        ? { draft }
        : { draft, expected: { revision: expected } },
    );
    if (!isPersistentDraft(data)) {
      return { ok: false, error: createAppError("INVALID_DRAFT_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function deleteBuildDraft(
  profileId?: string | null,
): Promise<IpcResult<DeleteDraftResult>> {
  try {
    const args = profileId != null ? { profile_id: profileId } : {};
    const data = await invoke<unknown>("delete_build_draft", args);
    if (!isRecord(data) || typeof data.deleted !== "boolean") {
      return { ok: false, error: createAppError("INVALID_DRAFT_RESPONSE") };
    }
    return { ok: true, data: { deleted: data.deleted } };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function getProfileSnapshot(
  profileId: string,
): Promise<IpcResult<ProfileInstalledSnapshotDto>> {
  try {
    const data = await invoke<unknown>("get_profile_snapshot", {
      profile_id: profileId,
    });
    if (!isProfileSnapshot(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export type ProfileWorldStatus = "valid" | "unknown" | "unavailable";

export interface ProfileWorlds {
  worlds: { name: string; status: ProfileWorldStatus }[];
  truncated: boolean;
  unavailable: boolean;
}

function isProfileWorlds(value: unknown): value is ProfileWorlds {
  return (
    isRecord(value) &&
    typeof value.truncated === "boolean" &&
    typeof value.unavailable === "boolean" &&
    Array.isArray(value.worlds) &&
    value.worlds.every(
      (world: unknown) =>
        isRecord(world) &&
        typeof world.name === "string" &&
        (world.status === "valid" ||
          world.status === "unknown" ||
          world.status === "unavailable"),
    )
  );
}

export async function listProfileWorlds(
  profileId: string,
): Promise<IpcResult<ProfileWorlds>> {
  try {
    const data = await invoke<unknown>("list_profile_worlds", {
      profile_id: profileId,
    });
    if (!isProfileWorlds(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
