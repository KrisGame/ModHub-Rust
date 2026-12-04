import type { Card, ProjectId } from "../shared/ipc/catalog";

export interface CatalogCard extends Card {
  canonicalId?: string;
  anchorKey?: string;
  listings?: [Card, Card];
}

export const catalogViews = ["grid", "list", "table"] as const;
export type CatalogView = (typeof catalogViews)[number];
export interface Layout {
  columns: number;
  stride: number;
}
export interface Anchor {
  key: string;
  index: number;
  offset: number;
}

export function sourceProjectKey(id: ProjectId): string {
  return JSON.stringify([id.source, id.id]);
}

export function projectKey(card: CatalogCard): string {
  return card.anchorKey ?? sourceProjectKey(card.id);
}

export function catalogLayout(view: CatalogView, width: number): Layout {
  if (view === "grid")
    return {
      columns: Math.max(1, Math.min(4, Math.floor((width + 8) / 232))),
      stride: 144,
    };
  return { columns: 1, stride: view === "list" ? 80 : 56 };
}

export function captureAnchor(
  keys: readonly string[],
  layout: Layout,
  top: number,
): Anchor | undefined {
  if (!keys.length) return;
  const row = Math.min(
    Math.floor(top / layout.stride),
    Math.ceil(keys.length / layout.columns) - 1,
  );
  const index = Math.max(0, row) * layout.columns;
  return {
    key: keys[index],
    index,
    offset: Math.max(0, top - row * layout.stride),
  };
}

export function restoreAnchor(
  keys: readonly string[],
  layout: Layout,
  anchor: Anchor,
  height: number,
  aliases?: ReadonlyMap<string, string>,
): number {
  const key = aliases?.get(anchor.key) ?? anchor.key;
  const match = keys[anchor.index] === key ? anchor.index : keys.indexOf(key);
  const index = match >= 0 ? match : Math.min(anchor.index, keys.length - 1);
  const last = Math.max(
    0,
    Math.ceil(keys.length / layout.columns) * layout.stride - height,
  );
  const offset = Math.min(anchor.offset, layout.stride - 1);
  return Math.max(
    0,
    Math.min(last, Math.floor(index / layout.columns) * layout.stride + offset),
  );
}

export function visibleRange(
  count: number,
  layout: Layout,
  top: number,
  height: number,
) {
  const rows = Math.ceil(count / layout.columns);
  const start = Math.max(
    0,
    Math.min(rows, Math.floor(top / layout.stride) - 2),
  );
  const end = Math.min(rows, Math.ceil((top + height) / layout.stride) + 2);
  return { start, end, rows };
}
