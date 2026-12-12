import { useEffect, useRef, useState } from "react";
import {
  cancelCatalogSearch,
  nextCatalogPage,
  startCatalogSearch,
  type Filters,
  type Source,
} from "../shared/ipc/catalog";
import { normalizeIpcError } from "../shared/ipc/app-error";
import {
  applyUpdate,
  pendingPage,
  pendingSearch,
  type SearchState,
} from "./catalog-state";

export function useCatalogSearch(
  query: string,
  selected: Source[],
  filters: Filters,
) {
  const [state, setState] = useState<SearchState>();
  const active = useRef<string>(undefined);
  const pageCalls = useRef(new Map<Source, number>());
  const constrained = Boolean(
    filters.kind ||
    filters.gameVersion?.trim() ||
    filters.loader ||
    filters.categories ||
    filters.license?.trim() ||
    filters.environment ||
    filters.releaseChannel,
  );
  const canSearch = Boolean((query.trim() || constrained) && selected.length);

  function invalidate() {
    const id = active.current;
    active.current = undefined;
    pageCalls.current.clear();
    if (id) void cancelCatalogSearch(id);
    setState(undefined);
  }

  useEffect(() => {
    if (!canSearch) return;
    const searchFilters = {
      ...filters,
      gameVersion: filters.gameVersion?.trim() || undefined,
      license: filters.license?.trim().toLowerCase() || undefined,
    };
    const id = crypto.randomUUID();
    active.current = id;
    const timer = window.setTimeout(() => {
      if (active.current !== id) return;
      setState(pendingSearch(id, selected));
      void startCatalogSearch(
        {
          requestId: id,
          query,
          sources: selected,
          filters: searchFilters,
        },
        (update) => {
          if (active.current !== id) return;
          if (
            "outcome" in update &&
            pageCalls.current.get(update.source) === update.page
          )
            pageCalls.current.delete(update.source);
          setState((current) => current && applyUpdate(current, update));
        },
        () => active.current === id,
      ).then((error) => {
        if (!error || active.current !== id) return;
        setState((current) =>
          selected.reduce(
            (result, source) =>
              result &&
              applyUpdate(result, {
                request_id: id,
                source,
                page: 1,
                outcome: { status: "error", error },
              }),
            current,
          ),
        );
      });
    }, 250);
    return () => {
      window.clearTimeout(timer);
      if (active.current === id) {
        active.current = undefined;
        void cancelCatalogSearch(id);
      }
    };
  }, [query, selected, filters, canSearch]);

  function loadPage(source: Source, page: number) {
    const requestId = active.current;
    if (!state || requestId !== state.id || pageCalls.current.has(source))
      return;
    pageCalls.current.set(source, page);
    setState((current) => current && pendingPage(current, source, page));
    void nextCatalogPage(requestId, source, page).then((result) => {
      if (
        result === true ||
        active.current !== requestId ||
        pageCalls.current.get(source) !== page
      )
        return;
      pageCalls.current.delete(source);
      setState(
        (current) =>
          current &&
          applyUpdate(current, {
            request_id: requestId,
            source,
            page,
            outcome: {
              status: "error",
              error: result || normalizeIpcError(undefined),
            },
          }),
      );
    });
  }

  return { state, canSearch, constrained, loadPage, cancel: invalidate };
}
