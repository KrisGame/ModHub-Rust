import type {
  Card,
  Membership,
  Outcome,
  Source,
  Update,
} from "../shared/ipc/catalog";
import { sourceProjectKey } from "./catalog-layout";
import type { CatalogCard } from "./catalog-layout";

type SourceStatus = Outcome & { page: number };
export interface SearchState {
  id: string;
  statuses: Partial<Record<Source, SourceStatus>>;
  cards: CatalogCard[];
  listings: Card[];
  matches: Membership[];
}

export function pendingSearch(id: string, selected: Source[]): SearchState {
  return {
    id,
    statuses: Object.fromEntries(
      selected.map((source) => [source, { status: "loading", page: 1 }]),
    ),
    cards: [],
    listings: [],
    matches: [],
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
  if (state.id !== update.request_id) return state;
  if (!("outcome" in update)) {
    return { ...state, matches: update.matches, cards: state.listings };
  }
  const status = state.statuses[update.source];
  if (status?.status !== "loading" || update.page !== status.page) return state;
  const next = {
    ...state,
    statuses: {
      ...state.statuses,
      [update.source]: { ...update.outcome, page: update.page },
    },
  };
  if (update.outcome.status !== "ready") return next;
  const { projects, matches = state.matches } = update.outcome;
  if (!projects.length && matches === state.matches) return next;
  const listings = [...state.listings, ...projects];
  return {
    ...next,
    listings,
    matches,
    cards: reconcile(listings, matches, state.cards),
  };
}

function reconcile(
  listings: Card[],
  matches: Membership[],
  previous: CatalogCard[],
): CatalogCard[] {
  if (!matches.length) return listings;
  const positions = new Map(
    listings.map((card, index) => [sourceProjectKey(card.id), index]),
  );
  const existing = new Map(previous.map((card) => [card.canonicalId, card]));
  const cards: (CatalogCard | undefined)[] = [...listings];
  for (const { projects, canonicalId } of matches) {
    const primary = positions.get(sourceProjectKey(projects[0]));
    const secondary = positions.get(sourceProjectKey(projects[1]));
    if (primary === undefined || secondary === undefined) continue;
    const index = Math.min(primary, secondary);
    const first = listings[primary];
    const second = listings[secondary];
    const old = existing.get(canonicalId);
    cards[index] =
      old?.listings?.[0] === first && old.listings[1] === second
        ? old
        : {
            ...first,
            canonicalId,
            anchorKey: sourceProjectKey(listings[index].id),
            listings: [first, second],
          };
    cards[Math.max(primary, secondary)] = undefined;
  }
  return cards.filter((card) => card !== undefined);
}
