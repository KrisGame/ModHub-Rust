import type { Card, Outcome, Source, Update } from "../shared/ipc/catalog";

type SourceStatus = Outcome & { page: number };
export interface SearchState {
  id: string;
  statuses: Partial<Record<Source, SourceStatus>>;
  cards: Card[];
}

export function pendingSearch(id: string, selected: Source[]): SearchState {
  return {
    id,
    statuses: Object.fromEntries(
      selected.map((source) => [source, { status: "loading", page: 1 }]),
    ),
    cards: [],
  };
}

export function pageToRequest(status?: SourceStatus): number | undefined {
  if (status?.status === "ready" && status.next === "more")
    return status.page + 1;
  if (status?.status === "error" && status.error.retryable) return status.page;
}

export function pendingPage(
  state: SearchState,
  source: Source,
  page: number,
): SearchState {
  if (page !== pageToRequest(state.statuses[source])) return state;
  return {
    ...state,
    statuses: { ...state.statuses, [source]: { status: "loading", page } },
  };
}

export function applyUpdate(state: SearchState, update: Update): SearchState {
  const status = state.statuses[update.source];
  if (
    state.id !== update.request_id ||
    status?.status !== "loading" ||
    update.page !== status.page
  )
    return state;
  return {
    ...state,
    statuses: {
      ...state.statuses,
      [update.source]: { ...update.outcome, page: update.page },
    },
    cards:
      update.outcome.status === "ready"
        ? [...state.cards, ...update.outcome.projects]
        : state.cards,
  };
}
