import { Channel, invoke } from "@tauri-apps/api/core";
import { isRecord, normalizeIpcError, parseNativeAppError } from "./app-error";
import type { AppError } from "./app-error";

export const sources = ["modrinth", "curseforge", "local"] as const;
export type Source = (typeof sources)[number];
export interface Card {
  id: { source: Source; id: string | number };
  title: string;
  summary: string | null;
}
export type Outcome =
  | { status: "loading" | "unavailable" }
  | { status: "ready"; projects: Card[] }
  | { status: "error"; error: AppError };
export interface Update {
  request_id: string;
  source: Source;
  outcome: Outcome;
}

function isSource(value: unknown): value is Source {
  return value === "modrinth" || value === "curseforge" || value === "local";
}

function parseCard(value: unknown, source: Source): Card | undefined {
  if (!isRecord(value) || !isRecord(value.id) || value.id.source !== source)
    return;
  const { id } = value.id;
  if (
    typeof value.title !== "string" ||
    (value.summary !== null && typeof value.summary !== "string")
  )
    return;
  if (
    source === "curseforge"
      ? typeof id === "number" && Number.isSafeInteger(id) && id > 0
      : typeof id === "string" && id.length > 0
  ) {
    if (typeof id === "string" || typeof id === "number")
      return { id: { source, id }, title: value.title, summary: value.summary };
  }
}

export function parseUpdate(value: unknown): Update | undefined {
  if (
    !isRecord(value) ||
    !isSource(value.source) ||
    typeof value.request_id !== "string"
  )
    return;
  const { request_id, source, status } = value;
  if (status === "unavailable")
    return { request_id, source, outcome: { status } };
  if (status === "error") {
    const error = parseNativeAppError(value.error);
    if (error) return { request_id, source, outcome: { status, error } };
  }
  if (
    status === "ready" &&
    Array.isArray(value.projects) &&
    value.projects.length <= 12
  ) {
    const projects = value.projects.map((project) =>
      parseCard(project, source),
    );
    if (projects.every((project) => project !== undefined))
      return { request_id, source, outcome: { status, projects } };
  }
}

let lastStart: Promise<unknown> = Promise.resolve();

export function startCatalogSearch(
  query: { requestId: string; query: string; sources: Source[] },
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
