import { invoke } from "@tauri-apps/api/core";
import { createAppError, isRecord, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";

export type ProfileLoader =
  "vanilla" | "fabric" | "forge" | "neo_forge" | "quilt";

export type ProfileState =
  | "draft"
  | "ready"
  | "installing"
  | "running"
  | "needs_repair"
  | "archived"
  | "deleting";

export interface WindowResolution {
  width: number;
  height: number;
}

export interface Profile {
  id: string;
  name: string;
  description: string;
  icon: string | null;
  game_version: string;
  loader: ProfileLoader;
  loader_version: string | null;
  java_selection: string | null;
  jvm_memory_mb: number | null;
  jvm_args: string[];
  resolution: WindowResolution | null;
  account_ref: string | null;
  state: ProfileState;
  revision: string;
  directory_name: string;
  created_at: string;
  updated_at: string;
  last_played_at: string | null;
  playtime_seconds: number;
}

export interface CreateProfileInput {
  name: string;
  description?: string;
  icon?: string | null;
  game_version: string;
  loader: ProfileLoader;
  loader_version?: string | null;
  java_selection?: string | null;
  jvm_memory_mb?: number | null;
  jvm_args?: string[];
  resolution?: WindowResolution | null;
  account_ref?: string | null;
}

export interface UpdateProfileInput {
  id: string;
  expected_revision: string;
  name?: string;
  description?: string;
  icon?: string | null;
  java_selection?: string | null;
  jvm_memory_mb?: number | null;
  jvm_args?: string[];
  resolution?: WindowResolution | null;
  account_ref?: string | null;
}

export interface CloneProfileInput {
  source_id: string;
  expected_revision: string;
  name: string;
  copy_worlds?: boolean;
  copy_config?: boolean;
  copy_screenshots?: boolean;
}

export interface ProfileRevisionInput {
  id: string;
  expected_revision: string;
}

export interface DeleteProfileInput {
  id: string;
  expected_revision: string;
  confirm: boolean;
}

export interface DeleteProfileResult {
  id: string;
  directory_name: string;
}

const VALID_LOADERS = new Set<string>([
  "vanilla",
  "fabric",
  "forge",
  "neo_forge",
  "quilt",
]);

const VALID_STATES = new Set<string>([
  "draft",
  "ready",
  "installing",
  "running",
  "needs_repair",
  "archived",
  "deleting",
]);

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

function isNullableNumber(value: unknown): value is number | null {
  return (
    value === null || (typeof value === "number" && Number.isFinite(value))
  );
}

function isResolution(value: unknown): value is WindowResolution | null {
  if (value === null) return true;
  return (
    isRecord(value) &&
    typeof value.width === "number" &&
    Number.isFinite(value.width) &&
    typeof value.height === "number" &&
    Number.isFinite(value.height)
  );
}

function isProfile(value: unknown): value is Profile {
  if (!isRecord(value)) return false;
  return (
    typeof value.id === "string" &&
    typeof value.name === "string" &&
    typeof value.description === "string" &&
    isNullableString(value.icon) &&
    typeof value.game_version === "string" &&
    typeof value.loader === "string" &&
    VALID_LOADERS.has(value.loader) &&
    isNullableString(value.loader_version) &&
    isNullableString(value.java_selection) &&
    isNullableNumber(value.jvm_memory_mb) &&
    Array.isArray(value.jvm_args) &&
    value.jvm_args.every((item) => typeof item === "string") &&
    isResolution(value.resolution) &&
    isNullableString(value.account_ref) &&
    typeof value.state === "string" &&
    VALID_STATES.has(value.state) &&
    typeof value.revision === "string" &&
    typeof value.directory_name === "string" &&
    typeof value.created_at === "string" &&
    typeof value.updated_at === "string" &&
    isNullableString(value.last_played_at) &&
    typeof value.playtime_seconds === "number" &&
    Number.isFinite(value.playtime_seconds) &&
    value.playtime_seconds >= 0
  );
}

export async function listProfiles(
  includeArchived = false,
): Promise<IpcResult<Profile[]>> {
  try {
    const data = await invoke<unknown>("list_profiles", {
      include_archived: includeArchived,
    });
    if (!Array.isArray(data) || !data.every(isProfile)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function getProfile(id: string): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("get_profile", { id });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function createProfile(
  profile: CreateProfileInput,
): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("create_profile", { profile });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function updateProfile(
  profile: UpdateProfileInput,
): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("update_profile", { profile });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function cloneProfile(
  request: CloneProfileInput,
): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("clone_profile", { request });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function archiveProfile(
  request: ProfileRevisionInput,
): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("archive_profile", { request });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function restoreProfile(
  request: ProfileRevisionInput,
): Promise<IpcResult<Profile>> {
  try {
    const data = await invoke<unknown>("restore_profile", { request });
    if (!isProfile(data)) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function deleteProfile(
  request: DeleteProfileInput,
  confirmRecoveryLoss = false,
): Promise<IpcResult<DeleteProfileResult>> {
  try {
    const data = await invoke<unknown>("delete_profile", {
      request,
      ...(confirmRecoveryLoss ? { confirm_recovery_loss: true } : {}),
    });
    if (
      !isRecord(data) ||
      typeof data.id !== "string" ||
      typeof data.directory_name !== "string"
    ) {
      return { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
    }
    return {
      ok: true,
      data: { id: data.id, directory_name: data.directory_name },
    };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
