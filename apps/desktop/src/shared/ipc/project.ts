import { invoke } from "@tauri-apps/api/core";
import { createAppError, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";
import type { Card, ProjectId, SourceId } from "./catalog";

type Channel = "release" | "beta" | "alpha" | { other: string };
type Loader = string | { other: string };
export type VersionId = SourceId & { readonly entity?: "version" };

export interface ProjectVersion {
  id: VersionId;
  name: string | null;
  number: string | null;
  game_versions: string[] | null;
  loaders: Loader[] | null;
  channel: Channel | null;
  published_at_unix_ms: number | null;
}

export interface ProjectFile {
  id: { version: VersionId; external_file: string };
  filename: string;
  size_bytes: number | null;
  hashes: { algorithm: string | { other: string }; digest: string }[];
  policy: "direct" | "manual" | "blocked" | "unknown";
  manual_url: string | null;
}

export interface ProjectImage {
  url: string;
  caption: string | null;
}

export interface ProjectMember {
  name: string;
  role: string | null;
  url: string | null;
}

export interface DeclaredDependency {
  kind:
    "required" | "optional" | "incompatible" | "embedded" | { other: string };
  target_project: ProjectId | null;
  target_version: VersionId | null;
  filename: string | null;
}

type RelationStatus =
  "declared" | "confirmed" | "inferred" | "unknown" | "contradictory";
type RelationArtifact =
  | { scope: "version"; id: VersionId }
  | { scope: "file"; id: ProjectFile["id"] };
export interface AssessedRelationship {
  origin: { project: ProjectId; artifact: RelationArtifact | null };
  target: {
    project: ProjectId | null;
    artifact: RelationArtifact | null;
    filename: string | null;
    declared_mod_id: string | null;
  };
  label: string | null;
  kind:
    | "required"
    | "optional"
    | "recommended"
    | "incompatible"
    | "embedded"
    | "addon"
    | "dependent"
    | "mention"
    | "ambiguous"
    | "not_required"
    | { unknown: string };
  context: {
    game_versions: string[] | null;
    loaders: Loader[] | null;
    version_constraint: string | null;
  };
  existence: RelationStatus;
  kind_status: RelationStatus;
  reason: string;
  identity_reason?: string | null;
  evidence: {
    origin: AssessedRelationship["origin"];
    source: string;
    observed_at_unix_ms: number | null;
    api_version: string | null;
    rule: string;
    locator: string | null;
  }[];
}

export interface ReverseRelationships {
  coverage: "partial" | "unavailable";
  entries: {
    origin_kind: Card["kind"];
    observation: AssessedRelationship;
  }[];
  official_url: string | null;
}

interface Requests {
  supplement: Record<string, never>;
  changelog: { version: VersionId };
  dependencies: { version: VersionId };
  overview: Record<string, never>;
  versions: { offset: number };
  files: { version: VersionId };
}

interface Responses {
  supplement: {
    description: string | null;
    members: ProjectMember[];
    suggestions?: AssessedRelationship[];
  };
  changelog: { text: string | null };
  dependencies: {
    entries: DeclaredDependency[];
    assessments?: AssessedRelationship[];
    truncated?: boolean;
  };
  overview: {
    project: Pick<Card, "id" | "title" | "summary" | "kind" | "author"> & {
      icon_url: string | null;
    };
    description: string | null;
    suggestions?: AssessedRelationship[];
    reverse?: ReverseRelationships;
    license: string | null;
    members: ProjectMember[];
    categories: string[] | null;
    game_versions: string[] | null;
    loaders: Loader[] | null;
    downloads: number | null;
    client_side: string | null;
    server_side: string | null;
    links: {
      kind: "website" | "source" | "issues" | "wiki" | "license" | "discord";
      url: string;
    }[];
    gallery: ProjectImage[];
  };
  versions: { versions: ProjectVersion[]; next: number | null };
  files: { files: ProjectFile[] };
}

export async function readProject<K extends keyof Requests>(
  action: K,
  view: string,
  input: Requests[K],
): Promise<IpcResult<Responses[K]>> {
  try {
    const data = await invoke<Responses[K] & { action: K }>(
      "read_project_view",
      {
        request: { action, view, ...input },
      },
    );
    if (data.action !== action) throw new Error("Unexpected project response");
    return { ok: true, data };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

let previousRegistration: Promise<unknown> = Promise.resolve();

export async function openProject(
  view: string,
  project: ProjectId,
  signal: AbortSignal,
): Promise<IpcResult<Responses["overview"]>> {
  const close = () =>
    invoke("close_project_view", { view }).catch(() => undefined);
  // Order registration only. Requests to the providers may overlap during cancellation.
  const registration = previousRegistration.then(async () => {
    if (signal.aborted) return false;
    await invoke("start_project_view", { view, project });
    if (signal.aborted) {
      await close();
      return false;
    }
    signal.addEventListener("abort", () => void close(), { once: true });
    return true;
  });
  previousRegistration = registration.catch(() => undefined);
  try {
    if ((await registration) && !signal.aborted) {
      const result = await readProject("overview", view, {});
      if (!signal.aborted) return result;
    }
    return { ok: false, error: createAppError("PROVIDER_CANCELLED") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export async function openProjectLink(url: string): Promise<IpcResult<void>> {
  try {
    await invoke("open_project_link", { url });
    return { ok: true, data: undefined };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
