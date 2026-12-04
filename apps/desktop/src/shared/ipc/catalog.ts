import { Channel, invoke } from "@tauri-apps/api/core";
import { isRecord, normalizeIpcError, parseNativeAppError } from "./app-error";
import type { AppError } from "./app-error";

export const sources = ["modrinth", "curseforge", "local"] as const;
export type Source = (typeof sources)[number];
export const kinds = [
  "mod",
  "resource_pack",
  "shader_pack",
  "data_pack",
  "world",
  "modpack",
] as const;
export const loaders = ["fabric", "forge", "neo_forge", "quilt"] as const;
export const sorts = [
  "relevance",
  "popularity",
  "downloads",
  "recently_updated",
  "newest",
  "title",
] as const;
export type CategoryId = { source: Source; id: string | number };
export interface CategoryOption {
  id: CategoryId;
  name: string;
}
export interface Filters {
  kind?: (typeof kinds)[number];
  gameVersion?: string;
  loader?: (typeof loaders)[number];
  categories?: { mode: "all" | "any"; ids: CategoryId[] };
  license?: string;
  environment?: "client" | "server";
  releaseChannel?: "release" | "beta" | "alpha";
  sort?: (typeof sorts)[number];
}
export type PageState = "more" | "end" | "limited" | "unknown";
export interface Card {
  id: { source: Source; id: string | number };
  title: string;
  summary: string | null;
  author?: string;
  kind?: (typeof kinds)[number];
  iconUrl?: string;
}
export type Outcome =
  | { status: "loading" | "unavailable" }
  | { status: "ready"; projects: Card[]; next: PageState }
  | { status: "error"; error: AppError };
export interface Update {
  request_id: string;
  source: Source;
  page: number;
  outcome: Outcome;
}

function isSource(value: unknown): value is Source {
  return value === "modrinth" || value === "curseforge" || value === "local";
}

function parseId(value: unknown, source: Source): CategoryId | undefined {
  if (!isRecord(value) || value.source !== source) return;
  const { id } = value;
  if (source === "curseforge") {
    if (typeof id === "number" && Number.isSafeInteger(id) && id > 0)
      return { source, id };
  } else if (typeof id === "string" && id.length > 0) {
    return { source, id };
  }
}

function parseCard(value: unknown, source: Source): Card | undefined {
  if (!isRecord(value)) return;
  const id = parseId(value.id, source);
  if (
    typeof value.title !== "string" ||
    (value.summary !== null && typeof value.summary !== "string")
  )
    return;
  if (id)
    return {
      id,
      title: value.title,
      summary: value.summary,
      author: typeof value.author === "string" ? value.author : undefined,
      kind: kinds.find((kind) => kind === value.kind),
      iconUrl: typeof value.icon_url === "string" ? value.icon_url : undefined,
    };
}

export function parseUpdate(value: unknown): Update | undefined {
  if (
    !isRecord(value) ||
    !isSource(value.source) ||
    typeof value.request_id !== "string" ||
    typeof value.page !== "number" ||
    !Number.isInteger(value.page) ||
    value.page < 1 ||
    value.page > 20
  )
    return;
  const { request_id, source, status, page, next } = value;
  if (status === "unavailable")
    return { request_id, source, page, outcome: { status } };
  if (status === "error") {
    const error = parseNativeAppError(value.error);
    if (error) return { request_id, source, page, outcome: { status, error } };
  }
  if (
    status === "ready" &&
    (next === "more" ||
      next === "end" ||
      next === "limited" ||
      next === "unknown") &&
    Array.isArray(value.projects) &&
    value.projects.length <= 12
  ) {
    const projects = value.projects.map((project) =>
      parseCard(project, source),
    );
    if (projects.every((project) => project !== undefined))
      return { request_id, source, page, outcome: { status, projects, next } };
  }
}

let lastStart: Promise<unknown> = Promise.resolve();

export function startCatalogSearch(
  query: {
    requestId: string;
    query: string;
    sources: Source[];
    filters?: Filters;
  },
  receive: (update: Update) => void,
  isCurrent: () => boolean,
): Promise<AppError | undefined> {
  const start = lastStart.then(async () => {
    if (!isCurrent()) return;
    try {
      const channel = new Channel<unknown>((payload) => {
        const update = parseUpdate(payload);
        if (update && isCurrent()) receive(update);
      });
      await invoke("start_catalog_search", { query, channel });
      if (!isCurrent()) void cancelCatalogSearch(query.requestId);
    } catch (error) {
      return normalizeIpcError(error);
    }
  });
  lastStart = start;
  return start;
}

export async function cancelCatalogSearch(requestId: string): Promise<void> {
  await invoke("cancel_catalog_search", { requestId }).catch(() => undefined);
}

export async function nextCatalogPage(
  requestId: string,
  source: Source,
  page: number,
): Promise<boolean | AppError> {
  try {
    return (
      (await invoke("next_catalog_page", { requestId, source, page })) === true
    );
  } catch (error) {
    return normalizeIpcError(error);
  }
}

export async function listCatalogCategories(
  source: Source,
): Promise<CategoryOption[]> {
  const response = await invoke<unknown>("list_catalog_categories", { source });
  if (!Array.isArray(response) || response.length > 1024)
    throw new Error("Invalid category response");
  return response.map((item: unknown) => {
    const id = isRecord(item) && parseId(item.id, source);
    if (!id || !isRecord(item) || typeof item.name !== "string")
      throw new Error("Invalid category response");
    return { id, name: item.name };
  });
}
