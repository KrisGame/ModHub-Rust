import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { createAppError, isRecord, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";
import type { ProjectId } from "./catalog";
import type { FileId } from "./preview";

export const PROFILE_CONTENT_CHANGED_EVENT = "profile:content_changed";
const MAX_IMPORT_BYTES = 128 * 1024 * 1024;

export type LocalContentKind =
  "mod" | "resource_pack" | "shader_pack" | "data_pack";
export type LocalCompatibility =
  "compatible_metadata" | "unknown" | "potential_conflict";
export type IdentificationConfidence =
  "exact_file" | "probable_project" | "unknown" | "unavailable";
export type ActivityBlockReason =
  | "stale_snapshot"
  | "profile_locked"
  | "protected_file"
  | "already_in_state"
  | "incomplete_dependency_evidence"
  | "required_changes"
  | "required_dependents";

export interface ActivityRequest {
  profile_id: string;
  entry_key: string;
  enabled: boolean;
}

export interface ActivityPreview {
  profile_revision: string;
  snapshot_fingerprint: string;
  blocked_reason: ActivityBlockReason | null;
  coverage: "complete" | "partial" | "unavailable";
  affected_entries: string[];
}

export interface LocalContentChange {
  profile_id: string;
  watch_id: string;
  generation: number;
  reconciliation_required: boolean;
  unavailable: boolean;
}

export interface LocalMutationReceipt {
  transaction_id: string;
  profile_id: string;
  target_revision: string;
  state: "completed";
}

export interface LocalImportResult {
  transaction: LocalMutationReceipt;
  content_kind: LocalContentKind;
  relative_path: string;
  title: string;
  compatibility: LocalCompatibility;
}

export interface LocalIdentification {
  source: "modrinth" | "curseforge";
  confidence: IdentificationConfidence;
  project: ProjectId | null;
  file: FileId | null;
}

function isContentChange(value: unknown): value is LocalContentChange {
  return (
    isRecord(value) &&
    typeof value.profile_id === "string" &&
    typeof value.watch_id === "string" &&
    typeof value.generation === "number" &&
    Number.isSafeInteger(value.generation) &&
    value.generation >= 0 &&
    typeof value.reconciliation_required === "boolean" &&
    typeof value.unavailable === "boolean"
  );
}

function isReceipt(value: unknown): value is LocalMutationReceipt {
  return (
    isRecord(value) &&
    typeof value.transaction_id === "string" &&
    typeof value.profile_id === "string" &&
    typeof value.target_revision === "string" &&
    value.state === "completed"
  );
}

function isImportResult(value: unknown): value is LocalImportResult {
  return (
    isRecord(value) &&
    isReceipt(value.transaction) &&
    typeof value.relative_path === "string" &&
    typeof value.title === "string" &&
    (value.content_kind === "mod" ||
      value.content_kind === "resource_pack" ||
      value.content_kind === "shader_pack" ||
      value.content_kind === "data_pack") &&
    (value.compatibility === "compatible_metadata" ||
      value.compatibility === "unknown" ||
      value.compatibility === "potential_conflict")
  );
}

function isActivityPreview(value: unknown): value is ActivityPreview {
  return (
    isRecord(value) &&
    typeof value.profile_revision === "string" &&
    typeof value.snapshot_fingerprint === "string" &&
    (value.blocked_reason === null ||
      value.blocked_reason === "stale_snapshot" ||
      value.blocked_reason === "profile_locked" ||
      value.blocked_reason === "protected_file" ||
      value.blocked_reason === "already_in_state" ||
      value.blocked_reason === "incomplete_dependency_evidence" ||
      value.blocked_reason === "required_changes" ||
      value.blocked_reason === "required_dependents") &&
    (value.coverage === "complete" ||
      value.coverage === "partial" ||
      value.coverage === "unavailable") &&
    Array.isArray(value.affected_entries) &&
    value.affected_entries.every((key: unknown) => typeof key === "string")
  );
}

function isIdentification(value: unknown): value is LocalIdentification {
  if (
    !isRecord(value) ||
    (value.source !== "modrinth" && value.source !== "curseforge")
  )
    return false;
  const source = value.source;
  const isId = (id: unknown) =>
    isRecord(id) &&
    id.source === source &&
    (source === "modrinth"
      ? typeof id.id === "string"
      : typeof id.id === "number" && Number.isSafeInteger(id.id));
  if (value.project !== null && !isId(value.project)) return false;
  switch (value.confidence) {
    case "exact_file":
      return (
        isRecord(value.file) &&
        isId(value.file.version) &&
        typeof value.file.external_file === "string"
      );
    case "probable_project":
      return value.project !== null && value.file === null;
    case "unknown":
    case "unavailable":
      return value.project === null && value.file === null;
    default:
      return false;
  }
}

async function localIpc<Result>(
  result: Promise<unknown>,
  validate: (value: unknown) => value is Result,
): Promise<IpcResult<Result>> {
  try {
    const data = await result;
    return validate(data)
      ? { ok: true, data }
      : { ok: false, error: createAppError("INVALID_PROFILE_RESPONSE") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function importLocalContent(
  profileId: string,
  expectedRevision: string,
  file: File,
  datapackWorld?: string,
): Promise<IpcResult<LocalImportResult>> {
  if (file.size === 0 || file.size > MAX_IMPORT_BYTES) {
    return { ok: false, error: createAppError("LOCAL_LIMIT_EXCEEDED") };
  }
  try {
    const metadata = JSON.stringify({
      profile_id: profileId,
      expected_revision: expectedRevision,
      filename: file.name,
      datapack_world: datapackWorld ?? null,
    }).replace(
      /[^\u0020-\u007e]/g,
      (character) =>
        `\\u${character.charCodeAt(0).toString(16).padStart(4, "0")}`,
    );
    return await localIpc(
      invoke("import_local_content", await file.arrayBuffer(), {
        headers: { "x-modhub-import": metadata },
      }),
      isImportResult,
    );
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export function previewContentActivity(request: ActivityRequest) {
  return localIpc(
    invoke("preview_content_activity", { ...request }),
    isActivityPreview,
  );
}

export function setContentActivity(
  activity: ActivityRequest,
  preview: ActivityPreview,
) {
  return localIpc(
    invoke("set_content_activity", {
      activity,
      expected_revision: preview.profile_revision,
      snapshot_fingerprint: preview.snapshot_fingerprint,
    }),
    isReceipt,
  );
}

export function identifyLocalContent(profileId: string, entryKey: string) {
  return localIpc(
    invoke("identify_local_content", {
      profile_id: profileId,
      entry_key: entryKey,
    }),
    (value): value is LocalIdentification[] =>
      Array.isArray(value) && value.every(isIdentification),
  );
}

export function watchProfileContent(
  profileId: string | null,
  watchId?: string,
) {
  return localIpc(
    invoke("watch_profile_content", {
      profile_id: profileId,
      watch_id: watchId ?? null,
    }),
    (value): value is LocalContentChange | null =>
      value === null || isContentChange(value),
  );
}

export function onLocalContentChanged(
  callback: (event: LocalContentChange) => void,
): Promise<UnlistenFn> {
  return listen<unknown>(PROFILE_CONTENT_CHANGED_EVENT, ({ payload }) => {
    if (isContentChange(payload)) callback(payload);
  });
}
