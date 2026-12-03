import type { Card, Outcome, Source, Update } from "../shared/ipc/catalog";

export interface SearchState {
  id: string;
  statuses: Partial<Record<Source, Outcome>>;
  cards: Card[];
}

export function pendingSearch(id: string, selected: Source[]): SearchState {
  return {
    id,
    statuses: Object.fromEntries(
      selected.map((source) => [source, { status: "loading" }]),
    ),
    cards: [],
  };
}

export function applyUpdate(state: SearchState, update: Update): SearchState {
  if (
    state.id !== update.request_id ||
    state.statuses[update.source]?.status !== "loading"
  )
    return state;
  return {
    id: state.id,
    statuses: { ...state.statuses, [update.source]: update.outcome },
    cards:
      update.outcome.status === "ready"
        ? [...state.cards, ...update.outcome.projects]
        : state.cards,
  };
}
